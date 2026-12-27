import { Settings, DESKTOP_KEYS_STORE, saveProfile, encodePicture, windowsDownload } from './settings.mjs';
import { isMacApp, isMobileDevice, isWindowsBrowser, macAccountHint, sendVoiceKey, setMacAccountHint, setMacNotifications, thisDevice } from './mac-settings.mjs';
import { icon, setIcon } from './icons.mjs';
import { textEl as element, cssPx, visibleView, placePopup, followViewport, dateTime, growText } from './dom.mjs';
import { actionLabel, Palette, ShortcutSheet } from './palette.mjs';
import { installFormatting } from './formatting.mjs';
import { ariaKeys, composing, desktopDedupe, desktopToggleFor, FORMATTING, inAppKey, installShortcuts, keyLabel, macOwnsKey, paintHints } from './shortcuts.mjs';
import { NoiseOffline, DELETE_UNDO_MS, unreachable } from '../offline.mjs';
import { RoomMedia, syncRangeFill, streamTitle, serverMutedMark } from './room-media.mjs';
import { installMacCall, installWindowsTray } from './mac-call.mjs';
import { installCallSleep } from './call-sleep.mjs';
import { formatDuration as spanText } from './voice-preview.mjs';
import { sendMetrics, toast } from './streaming.mjs';
import { qualityReporter } from './stream-quality.mjs';
import { ScreenShare } from './screen-share.mjs';
import { setUpdateGuard, renderUpdate, showWindowsUpdate } from './pwa.mjs';
import { syncMobile } from './mobile.mjs';
import { AttachmentList, fileSize, readChatClipboard } from './attachments.mjs';
import { canCompress, compressClip } from './chat-video.mjs';
import { MessageSearch, termSpans } from './search.mjs';
import { ContextWindow, FeedWindow } from './context-window.mjs';
import { rememberedGuest, rememberJoinedGuest, forgetGuest, migrateLegacyGuest, serverDestination, inviteParts, redeemInvite, makeInvite, serverInitials } from './invites.mjs';
import {
  REMEMBER_SESSION_MS,
  EXPIRED_SESSION_MESSAGE,
  normalizeTabSession,
  saveRememberedSession,
  loadRememberedSession,
  forgetRememberedSession,
  sessionLockCopy,
} from './device-session.mjs';
import { createInvitePage } from './invite-page.mjs';
import { createManagement, openDialog } from './management.mjs';
import { createCrossDm } from './cross-dm.mjs';
import {
  CustomEmojiCache,
  renderRichBody,
  loadFavoriteGifs,
  saveFavoriteGif,
  removeFavoriteGif,
  scopeFavorites,
  uploadSoundboardClip,
  formatDuration,
  askConfirm,
} from './extras.mjs';
import { parseMarkdown, excerpt, visibleLinks, visibleText, hasSpoiler, continuesGroup, slashMatches, parseSlash, mentionQuery, mentionMatches, emojiSearch, readState, newerReadState, READ_COUNTERS, isActivityRow, isUnreadRow, withLocalRead, unreadView, badgeCount, railCounts, arrival, inboxEntries, inboxAgo } from './chat.mjs';
import { MAX_PINS, isThreadReply, canHaveThread, canPinMessage, canPin, splitThreads, threadSummary, threadUnread, withThreadReads, firstNewReply, threadList, pinnedList, replyCount, ago, threadTitle, messageGist } from './threads.mjs';

const $ = (id) => document.getElementById(id);
const sessionKey = 'noise.web.session.v1';
// A loaded shell starts a new retry budget for the next outage.
try { sessionStorage.removeItem('noise.sw.retryAttempt'); } catch {}
// Browser tabs can clone sessionStorage. Each open document owns its own lease.
let presenceClient, pageHidden = false, voiceStatusKnown = false;
const resumeKey = 'noise.voice.update.v1';
let preservingCall = false;
function takeReloadIntent() {
  try {
    const raw = sessionStorage.getItem(resumeKey);
    sessionStorage.removeItem(resumeKey);
    if (raw && performance.getEntriesByType('navigation')[0]?.type === 'reload') return JSON.parse(raw);
  } catch {}
}
const reloadIntent = takeReloadIntent();
const clock = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' });
const dayLabel = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
const joinedDate = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
let store,
  media,
  share,
  channel,
  settings,
  // Roles, permissions, moderation, voice invites and channel management
  // (management.mjs), one per signed-in store.
  mgmt = null,
  // The kick or ban that ended this session (its `moderation` event), for
  // the removal screen.
  removalNotice = null,
  // my_permissions is read again with the next refresh.
  permsStale = true,
  emojiCache,
  remoteVoice = null,
  eventLoopCancel = null,
  soundboardClips = [],
  dmList = [],
  // The direct messages inbox (openInbox): shown, its Find text, its last
  // drawing, and the channel the server tile goes back to over a DM.
  inboxOpen = false,
  inboxQuery = '',
  inboxSignature = '',
  lastServerChannel = null, lastVoiceRoom = null,
  replyingTo = null,
  lastTypingSent = 0,
  profiles = new Map(),
  members = new Map(),
  lastOnlineMembers = [],
  rosterOpenDesktop = true,
  lastStatusText = '',
  refreshing,
  rosterRequest,
  renderVersion = 0,
  // The send in progress (a token per queue operation, null when none).
  sendOp = null,
  // Slash actions: one at a time, and the composer revision they started from.
  slashRunning = false,
  // The slash action in progress: { origin } (its channel), or null.
  runningCommand = null,
  // Messages that could not be sent, from every channel (the Unsent list).
  unsentItems = [],
  serverInfo = { version: '' },
  serverProfile = { name: null, icon_hash: null };
const typingByChannel = new Map();
// The command palette and the shortcut sheet (work package 9), page-wide.
let palette = null, shortcutSheet = null;
// Message search (search.mjs, work package 5): it searches on the host and
// shows results in the feed (showInFeed); Esc puts the feed back
// (feedPlace, restoreFeedPlace). While open it covers the feed (overlayOpen).
const search = new MessageSearch({
  store: () => store,
  locked: () => sessionLocked,
  profile: () => store?.p ?? null,
  serverName,
  channels: () => [
    ...(settings?.channels || []).filter((c) => c.accessible && channelSupportsChat(c)).map((c) => ({ id: c.channel_id, name: c.name, kind: c.kind, private: !!c.private })),
    ...dmList.map((d) => ({ id: d.channel_id, name: d.name, kind: 'dm' })),
  ],
  members: () => [...members].map(([id, name]) => ({ id, name })),
  memberName: (id) => members.get(id) || 'Former member',
  avatar: avatarFor,
  readable: (id) => (dmList.some((d) => d.channel_id === id) || !!settings?.channels?.some((c) => c.channel_id === id && c.accessible)) && !revokedChannels.has(id) && !lapsedChannels.has(id),
  current: () => channel?.channel_id ?? null,
  show: showInFeed,
  // A result in a thread, landed on (Enter): its pane opens on the reply.
  openThread: (c, root, seq) => {
    if (channel?.channel_id !== c || !threadRootOf(root)) return false;
    openThread(root, $('feed').querySelector('[data-seq="' + Number(root) + '"]'), { at: seq });
    return threadView.channel === c && threadView.root === root;
  },
  retarget: retargetShown,
  // A result no longer wanted (Esc): its context request, if any, is
  // abandoned now, not when its reply comes.
  abandon: () => contextWindow.cancel(),
  place: feedPlace,
  restore: restoreFeedPlace,
  signIn: signInAgain,
  // Search opening, or asked for again (Ctrl F) while something covers it:
  // one surface is active, so every popover and picker open closes first,
  // then a drawer (search takes the conversation; focus goes back to where
  // they were opened from before search takes it).
  opening: () => {
    // The palette and the shortcut sheet (work package 9) are modal dialogs
    // that own their keys, so Ctrl F never reaches here while they are open;
    // should anything else open search under them, they close first.
    palette?.close();
    shortcutSheet?.close();
    closePopovers();
    // Search and the thread pane (work package 6) both take the members
    // pane's place: one at a time, so an open thread closes (its draft stays).
    closeThread({ focus: false });
    if (document.body.dataset.navOpen === 'true' || document.body.dataset.peopleOpen === 'true') setDrawer();
  },
  // What covers the feed now besides search's sheet (a drawer open), for
  // In view: only the feed's part left uncovered counts.
  coverRects: () => [document.body.dataset.navOpen === 'true' ? $('navigation') : null, document.body.dataset.peopleOpen === 'true' ? $('people') : null]
    .filter((x) => x?.checkVisibility?.()).map((x) => x.getBoundingClientRect()),
  // Search opened, closed, its phone sheet stepped aside, or the layout
  // changed: what covers the conversation (a channel drawer open at compact
  // closes with search), and the members toggle's state (search takes the
  // members pane's place).
  covered: () => {
    if (document.body.dataset.navOpen === 'true' && !navIsDrawer()) setDrawer();
    else syncCovered();
    syncRosterVisibility();
  },
  // Where focus goes when search closes: the first of `tries` that can take
  // it (drawn, enabled, not inert), then the page's order's end.
  focusBack: (tries) => focusFirst([...tries.map((t) => () => (usable(t) ? t : null)), ...focusTail()]),
});
// A search result older than this device keeps: the host's window of
// messages around it (context-window.mjs, the context op), drawn above the
// kept rows with a way back to the present. Never stored, never read or
// counted as new (feedReadable, unreadRows). Its rows have the content
// identity of cached rows and follow the same signals (messageContent);
// it goes with Esc, Jump to present, another channel, a teardown and the
// channel's read state (dropReadState).
const contextWindow = new ContextWindow({
  idOf: (c, m) => contentId(c, m),
  changed: () => { if (store && channelSupportsChat(channel)) renderFeed().catch(() => {}); },
});
const collapsedKey = 'noise.sectionsCollapsed.v1';
const collapsedSections = new Set((() => { try { const v = JSON.parse(localStorage.getItem(collapsedKey)); return Array.isArray(v) ? v.filter((x) => typeof x === 'string').slice(0, 64) : []; } catch { return []; } })());
// Read state per channel, from the host (work package 4): channel id ->
// state (chat.mjs readState). pendingRead: what this device has read and
// sent as mark_read, until a state from the host covers it.
const readStates = new Map();
const pendingRead = new Map();
let readNotifyReady = false, readPaint = false, muteTimer = 0, readHeld = false;
// Moves whenever this page drops a channel's read state (access lost, a
// lease lapsed); droppedAt keeps the value each channel was dropped at. A
// state for that channel in a reply asked for before then is stale.
let accessGen = 0;
const droppedAt = new Map();
// Threads and pins (work package 6). threadView is the open thread pane:
// its channel and root seq (null when closed), what opened it (focus goes
// back there), the thread's read marker when it opened (`newAfter`: where
// "new" goes) and the newest reply drawn. threadDrafts: the pane's unsent
// text per profile, channel and root. pendingThreadRead: what this device
// has read in threads and sent as mark_thread_read (channel -> Map root
// seq -> seq), until a state from the host covers it.
// `at`: the reply the pane opens on (a search result in the thread), marked
// and in view; null opens at the first new reply (or the end).
// `fromWindow`: its root came from a search window (not kept here), so the
// pane goes quietly with the window.
const closedThread = () => ({ channel: null, root: null, from: null, newAfter: null, latest: 0, placed: false, gone: null, expires: null, at: null, fromWindow: false });
let threadView = closedThread();
let threadPaneGeneration = 0;
const threadDrafts = new Map();
const pendingThreadRead = new Map();
// What the last renderFeed read for the open channel (the pane and the
// Threads and Pinned lists draw from it) and the open Pinned list's
// list_pins ({ channel, pins: null until it answers, loading, failed }).
// windowFeed and windowReplies: a search window's rows from the host
// (contextWindow) the device does not keep, split the same way, so a
// result in a thread opens its pane; only the pane reads them.
const emptyThreadData = () => ({ channel: null, feed: [], replies: new Map(), windowFeed: [], windowReplies: new Map(), outbox: [], locked: false, ctx: '' });
// A thread's root as the pane reads it: kept, else from a search window.
function threadRootOf(seq) {
  return threadData.feed.find((m) => m.seq === seq) ?? threadData.windowFeed.find((m) => m.seq === seq) ?? null;
}
// A thread's replies, oldest first: the kept ones, with a search window's
// that are not kept (the kept copy wins).
function threadRepliesOf(seq) {
  const kept = threadData.replies.get(seq) || [];
  const shown = threadData.windowReplies.get(seq) || [];
  if (!shown.length) return kept;
  const have = new Set(kept.map((m) => m.seq));
  return [...kept, ...shown.filter((m) => !have.has(m.seq))].sort((a, b) => a.seq - b.seq);
}
let threadData = emptyThreadData();
let pinsFetch = null;
// The currently open pane's read request and retry backoff.
let threadMarkTimer = null;
let sendingThreadMark = false;
let threadMarkTries = 0;
// Thread entries for roots a read state leaves out ('channel:root' ->
// { root_seq, last_read_seq, latest_seq, unread, mentions }).
const threadExtra = new Map();
// GIFs seen in the server, for the GIF picker: the GIF links each message
// shows (never one inside a spoiler), kept per message so an edit or delete
// that hides or removes one takes it out again. 'channel:row key' -> entry.
// A chat event moves its channel's entries to heldGifs at once; they come
// back only from the message as stored by a sync that began after the event.
const seenGifs = new Map();
const heldGifs = new Map();
// Per channel: chat events seen, and the sync run that reflects the latest.
const gifEvents = new Map();
const gifWant = new Map();
const gifAsked = new Map();
// Message content signal. Every surface that shows something derived from a
// message (its feed row and the reply quotes of other rows, the composer's
// reply bar, the More menu, the image lightbox, the GIF index behind the
// picker) follows it by 'channel:row key'. renderFeed compares each message
// it reads with what it last saw and fires the subscribers when the body,
// kind, event detail or attachments change, or when the message is gone
// (deleted, expired, locked away, or its channel left the screen): an edit,
// a delete, a sync update or a concealing edit alike. Reactions are not
// content. Subscribers recompute from the message passed (null when gone)
// or close, in the same task, so before the next frame.
const contentSeen = new Map(); // id -> { sig, seq } last read, every channel
const contentWatch = new Map(); // id -> Set of subscribers; '*' for all
// Spoilers revealed per message (content id) while its body stays the same:
// id -> { body, gs: Set of spoiler g }. A row drawn again keeps them open.
const revealedSpoilers = new Map();
const drafts = new Map();
const compressedOriginals = new WeakMap(), compressionNotes = new WeakMap();
let clipJob = null;
const fileDrafts = new Map(),
  attachmentPolicy = new Map();
const draftFiles = new AttachmentList(),
  threadDraftFiles = new AttachmentList(),
  historyFiles = new AttachmentList();

// The host answers a burst beyond its database slots with server_busy before
// any handler runs, so a refused request is safe to send again. Reads and
// sign-in retry at the request boundary (about 0.5 + 1 + 1.5 + 2 s) instead of
// leaving the page empty or stale. The pause is jittered so clients refused
// in the same burst do not all come back in the same instant.
const BUSY_RETRIES = 5;
// Joining and opening a session are user-initiated and idempotent, so they
// wait longer (about 14 s) before showing the busy message.
const CONNECT_RETRIES = 8;
const busyPause = (attempt) => new Promise((resolve) => setTimeout(resolve, 500 * attempt * (0.75 + Math.random() * 0.5)));
// Database slots full: ok:false server_busy; request slots full: HTTP 503.
const isBusy = (e) => e?.message === 'server_busy' || e?.message === 'HTTP 503';
async function retryBusy(run, tries = BUSY_RETRIES) {
  for (let attempt = 1; ; attempt++) {
    try { return await run(); }
    catch (e) { if (!isBusy(e) || attempt >= tries) throw e; }
    await busyPause(attempt);
  }
}
const knownChannel = (id) => dmList.some((d) => d.channel_id === id) || !!settings?.channels?.some((c) => c.channel_id === id);
function requestRefresh() { refresh(); }
const svgUse = (symbol, className = '') => icon(symbol, 0, className);
function serverName() {
  return $('server-heading')?.textContent?.trim() || location.host;
}
// The owner-set server name and icon, from whoami and every list_channels.
// `serverProfile` is what the host last reported and is published at once
// (name first); `serverIcon` is the icon that actually loaded. A failed or
// busy icon read leaves serverIcon behind, so the next report fetches again;
// a read that returns after a newer report is dropped.
let serverIcon = { hash: null, url: '' }, serverIconLoading = null, macSignedInStore = null;
function reportMacSignedIn(current, who = settings?.me, clearName = false) {
  if (store !== current || sessionLocked || current.view || !isMacApp()) return;
  const payload = {};
  if (who && !who.username && window.noiseMac.features?.includes('upgradeGuest')) {
    payload.guestMemberId = who.member_id;
  }
  const name = typeof serverProfile.name === 'string' ? serverProfile.name.trim() : '';
  if (name) payload.serverName = name;
  else if (clearName) payload.serverName = '';
  macSignedInStore = current;
  window.noiseMac.request('signedIn', payload).catch(() => {});
}
function publishServerProfile() {
  const iconUrl = serverProfile.icon_hash && serverIcon.hash === serverProfile.icon_hash ? serverIcon.url : '';
  settings?.setServerProfile(serverProfile, iconUrl);
  window.dispatchEvent(new CustomEvent('noise:server-profile', { detail: { name: serverProfile.name || '', iconUrl } }));
}
function applyServerProfile(current, server) {
  if (current !== store) return;
  const name = typeof server?.name === 'string' ? server.name : null;
  const hash = typeof server?.icon_hash === 'string' ? server.icon_hash : null;
  const hadName = typeof serverProfile.name === 'string' && !!serverProfile.name.trim();
  const nameChanged = name !== serverProfile.name;
  const changed = nameChanged || hash !== serverProfile.icon_hash;
  serverProfile = { name, icon_hash: hash };
  if (changed) publishServerProfile();
  if (nameChanged && macSignedInStore === current) reportMacSignedIn(current, settings?.me, hadName && !name?.trim());
  if (hash && serverIcon.hash !== hash && serverIconLoading !== hash) loadServerIcon(current, hash);
}
async function loadServerIcon(current, hash) {
  serverIconLoading = hash;
  try {
    const icon = await retryBusy(() => current.host('account', { op: 'get_server_icon' }));
    // A newer report (or sign-out) wins; the host may also have moved on.
    if (current !== store || serverProfile.icon_hash !== hash || icon.hash !== hash) return;
    if (!['image/png', 'image/jpeg', 'image/webp'].includes(icon.content_type)) return;
    const bytes = Uint8Array.from(atob(icon.data_b64), (c) => c.charCodeAt(0));
    if (serverIcon.url) URL.revokeObjectURL(serverIcon.url);
    serverIcon = { hash, url: URL.createObjectURL(new Blob([bytes], { type: icon.content_type })) };
    publishServerProfile();
  } catch {
    // Left unloaded: the next whoami / list_channels report retries.
  } finally {
    if (serverIconLoading === hash) serverIconLoading = null;
  }
}
function clearServerProfile() {
  serverIconLoading = null;
  if (serverIcon.url) URL.revokeObjectURL(serverIcon.url);
  serverIcon = { hash: null, url: '' };
  serverProfile = { name: null, icon_hash: null };
  window.dispatchEvent(new CustomEvent('noise:server-profile', { detail: { name: '', iconUrl: '' } }));
  window.dispatchEvent(new CustomEvent('noise:unread', { detail: { dms: 0, mentions: 0 } }));
}
function roleLabelFor(memberId, fallbackRank) {
  const online = lastOnlineMembers.find((m) => m.member_id === memberId);
  const rank = online?.rank || profiles.get(memberId)?.rank || fallbackRank;
  if (rank === 'owner') return 'Owner';
  if (rank === 'moderator') return 'Moderator';
  if (online?.role_name && !['Members', 'Owners', 'Moderators'].includes(online.role_name)) {
    return online.role_name;
  }
  return '';
}
let statusStamp = 0;
// Transient notices get their own live region (#notice), shown at every
// width and with the statusline off; chrome redraws never write to it. A
// notice fades after a few seconds unless it is sticky (offline).
let noticeTimer = 0;
// `kept`: an answer to what the reader just did (a slash command's "Mic
// muted."): a refresh that ends after it does not clear it as stale (the
// command itself may have started that refresh); it goes on its timer.
let lastStatusKept = false;
function status(text, { sticky = false, kept = false } = {}) {
  statusStamp++;
  lastStatusText = text;
  lastStatusKept = !!text && kept;
  clearTimeout(noticeTimer);
  $('channel-description').textContent = text;
  $('notice').classList.toggle('is-shown', !!text);
  if (text && !sticky) noticeTimer = setTimeout(() => status(''), 6000);
}
// Account keeps the manual sync and its time. A refresh
// that kept part of the page from before (a busy host refused the roster or
// a room's presence) does not move it; the item says it was partial instead.
function markSynced(partial = false) {
  const item = $('menu-refresh');
  item.hidden = !partial || !$('offline-banner').hidden;
  if (partial) {
    $('account-sync').textContent = 'Partial refresh' + (item.dataset.synced ? ' · Last synced ' + item.dataset.synced : '');
    item.dataset.partial = 'true';
    $('menu-synced').textContent = 'partial';
    item.title = 'The last refresh was partial: the server was busy. ' +
      (item.dataset.synced ? 'Last full sync ' + item.dataset.synced + '.' : 'No full sync yet.');
    return;
  }
  const time = clock.format(Date.now());
  delete item.dataset.partial;
  $('menu-synced').textContent = time;
  item.dataset.synced = time;
  $('account-sync').textContent = item.title = 'Last synced ' + time;
}
// Sign-out and account switching clear every draft. Only a verified
// recovery of the locked profile can replace its controllers in place.
const entryBlocked = !window.isSecureContext || !navigator.locks || !window.indexedDB
  ? 'Open this server over HTTPS or loopback to use chat.' : '';
let sessionAttempt = 0;
let keychainUnavailable = false;
function loginScreen(message = '', resume = false) {
  // A locked page can keep the requested channel only for that same account.
  if (!resume && store) pendingLink = null;
  sessionAttempt++;
  clearSessionExpiry();
  $('reauth').close();
  $('reauth-form').reset();
  $('reauth-user').value = $('reauth-title').textContent = $('reauth-status').textContent = '';
  $('reauth-note').textContent = '';
  $('reauth-note').hidden = true;
  $('reauth-name').textContent = $('reauth-mark').textContent = '';
  $('reauth-remember').checked = false;
  $('login-remember').checked = false;
  $('password').value = '';
  lockedMedia = { call: false, share: false, listenOnly: false, expired: false };
  lockedPlace = null;
  lockedByExpiry = false;
  syncSessionBanner();
  teardownSession();
  invitePage.hide();
  resetForgotForm();
  entryMode(joining);
  $('desktop-hint').hidden = true;
  sayHi = null;
  if ($('invite-editor').open) $('invite-editor').close();
  if ($('account-editor').open) $('account-editor').close();
  eventLoopCancel?.abort();
  eventLoopCancel = null;
  remoteVoice = null;
  voiceStatusKnown = false;
  drawVoiceTransfer();
  $('offline-banner').hidden = true;
  clearInterval(offlineRetry);
  emojiCache?.dispose();
  emojiCache = null;
  soundboardClips = [];
  dmList = [];
  crossDm.reset();
  inboxOpen = false;
  inboxQuery = $('inbox-find').value = '';
  lastServerChannel = lastVoiceRoom = null;
  $('menu-refresh').hidden = true;
  delete $('menu-refresh').dataset.synced;
  delete $('menu-refresh').dataset.partial;
  $('account-sync').textContent = $('menu-synced').textContent = '';
  syncInboxMode();
  renderInbox();
  $('typing-bar').classList.remove('is-active');
  $('typing-bar').said = '';
  stepTypingDots();
  $('typing-text').replaceChildren();
  $('unsent-notice').hidden = $('unsent-open').hidden = true;
  Object.assign(feedView, { channel: null, newAfter: null, latest: 0, pending: 0, awaitRead: false });
  clearReadStates();
  typingByChannel.clear();
  sessionLocked = false;
  $('me-controls').hidden = false;
  $('account-password').value = $('recovery-code').value = '';
  $('share-link').value = '';
  const closingStore = store;
  store = null;
  renderUpdate();
  settings?.close();
  profiles.clear();
  media?.close();
  share?.close();
  settings = null;
  share = null;
  media = null;
  closingStore?.close();
  store = channel = refreshing = null;
  rosterRequest = null;
  leaveHeard = null;
  renderVersion++;
  members.clear();
  lastOnlineMembers = [];
  lastStatusText = '';
  if (!resume) {
    drafts.clear();
    threadDrafts.clear();
    fileDrafts.clear();
  }
  threadExtra.clear();
  releaseThreadMarks();
  closeThread({ focus: false });
  for (const [, menu] of LIST_MENUS) closeListMenu(menu);
  slashSaved.clear();
  slashSubmitted.clear();
  draftRevisions.clear();
  cancelCompression();
  attachmentPolicy.clear();
  drawDraftFiles();
  for (const id of ['channels', 'feed', 'online-members']) $(id).replaceChildren();
  $('user-name').textContent = $('message').value = '';
  $('user-status').textContent = 'Online';
  $('roster-count').textContent = '';
  $('channel-topic').textContent = '';
  $('side-invite').hidden = $('head-invite').hidden = true;
  clearServerProfile();
  stopStatusline();
  syncMobile({ media: null, channel: null });
  $('stage-view-switcher').hidden = true;
  $('return-to-voice-btn').hidden = true;
  $('entry').hidden = resume;
  $('panes').hidden = !resume;
  $('login-status').textContent = entryBlocked || message;
  $('session-banner').hidden = true;
  // Kicked or banned (rc.4): the reason, before the sign-in form.
  for (const card of document.querySelectorAll('.voice-invite-card')) card.remove();
  clearTimeout(inviteRowTimer);
  mgmt?.reset();
  mgmt = null;
  permsStale = true;
  showRemoval(removalNotice);
  removalNotice = null;
  setDrawer();
}
// The host hands a removed session its kick or ban event once, in the wait
// that was open (rc.4). Another request can end the session first: the
// sign-in screen is up by then, so the reason replaces it there.
function lateRemoval(res, me) {
  const ev = (Array.isArray(res?.events) ? res.events : []).find((e) => e?.kind === 'moderation' && e.member_id === me.id && (e.action === 'kicked' || e.action === 'banned'));
  if (!ev || store || $('entry').hidden || !$('removed-screen').hidden) return;
  showRemoval({ action: ev.action, reason: typeof ev.reason === 'string' ? ev.reason : '', actorName: members.get(ev.actor_id) || '', serverName: me.server });
}
async function lastWord({ token, pin, since, me }) {
  for (let i = 0; i < 3 && !store && $('removed-screen').hidden; i++) {
    if (i) await new Promise((r) => setTimeout(r, 400));
    const response = await fetch('/api/v1/request', {
      method: 'POST', cache: 'no-store', credentials: 'omit', redirect: 'error', signal: AbortSignal.timeout(5000),
      headers: { 'Content-Type': 'application/json', ...(pin ? { 'X-Noise-Server-Pin': pin } : {}) },
      body: JSON.stringify({ session: token, request: { area: 'events', command: { op: 'wait', since, timeout_ms: 0 } } }),
    });
    const data = await response.json().catch(() => null);
    if (data?.ok === true) lateRemoval(data.result, me);
  }
}
function showRemoval(notice) {
  const box = $('removed-screen');
  if (!box) return;
  box.hidden = !notice;
  $('login').hidden = !!notice;
  if (!notice) return;
  const banned = notice.action === 'banned';
  $('removed-title').textContent = (banned ? 'You were banned from ' : 'You were kicked from ') + (notice.serverName || 'this server');
  $('removed-detail').textContent = banned ? 'You can’t rejoin unless a moderator unbans you.' : 'You can rejoin with a new invite.';
  $('removed-reason').hidden = !notice.reason;
  $('removed-reason').textContent = notice.reason || '';
  $('removed-by').textContent = notice.actorName ? 'By ' + notice.actorName : '';
  box.dataset.action = notice.action;
  $('removed-ok').textContent = banned ? 'Back to sign-in' : 'Use another invite link';
  $('forgot-form').hidden = true;
  $('login-status').textContent = '';
  $('removed-ok').focus();
  // Kicked or banned: the server leaves this device's server list (the
  // browser's shortcuts and the Windows app's launcher; shell.js).
  if (notice.action === 'kicked' || notice.action === 'banned') window.dispatchEvent(new CustomEvent('noise:server-removed', { detail: { origin: location.origin } }));
}
// The session's message content leaves the page, in one place: every
// overlay closes and is emptied (Unsent, the GIF picker and its tiles, the
// emoji and sound pickers, menus, the member card, the lightbox, the reply
// bar, editors, the slash list) and every message-derived cache and all
// reveal memory are cleared. Runs on sign-out, a session lock and another
// tab's sign-out, before the sign-in screen or the locked feed is drawn.
function teardownSession() {
  for (const id of ['message-menu', 'context-menu', 'member-card', 'emoji-popover', 'gif-popover', 'soundboard-popover']) {
    const pop = $(id);
    if (!pop) continue;
    try { if (pop.matches(':popover-open')) pop.hidePopover(); } catch {}
    pop.replaceChildren();
  }
  clearMessageMenu();
  clearEmojiTarget();
  // Work package 6: the thread pane and the Threads and Pinned lists.
  closeThread({ focus: false });
  for (const id of ['threads-menu', 'pins-menu']) closeListMenu(id);
  closeMessageContext();
  pinsFetch = null;
  threadData = emptyThreadData();
  gifPickerRefresh = null;
  for (const editor of [...openEditors]) editor.close();
  editDrafts.clear();
  recoveredEdits.clear();
  drawRecoveredEdits();
  closeLightbox();
  if ($('unsent-confirm').open) $('unsent-confirm').close();
  if ($('unsent-dialog').open) $('unsent-dialog').close();
  $('unsent-summary').replaceChildren();
  $('unsent-list').signature = null;
  $('typing-bar').removeAttribute('data-unsent');
  recoveryErrors.clear();
  expandedFiles.clear();
  // A delete question shows a message excerpt: it goes with the session.
  if ($('delete-dialog').open) { $('delete-dialog').opener = null; $('delete-dialog').close(); }
  clearDeleteUndoUI();
  unsentShown.clear();
  unsentItems = [];
  $('unsent-list').replaceChildren();
  setReply(null);
  closeSlash();
  closeMention();
  seenGifs.clear();
  heldGifs.clear();
  gifEvents.clear();
  gifWant.clear();
  gifAsked.clear();
  contentSeen.clear();
  revealedSpoilers.clear();
  revokedChannels.clear();
  historyFiles.clear();
  scopeFavorites(null);
  // The palette lists this session's channels and people: it closes too.
  palette?.close(false);
  search.reset();
  contextWindow.drop();
  // The feed's last read (a whole channel's rows, private ones too, and the
  // outbox), its window over them and the unread rows taken from them.
  lastFeedRead = null;
  unreadMemo = null;
  feedWin.reset();
  // The service worker sweeps Cache Storage (pwa.mjs).
  window.dispatchEvent(new Event('noise:session-cleared'));
}
// A session locked here or in another tab of this profile (the host
// refused one of its sessions): until it signs in again, the page shows
// only what a locked profile may (public history, every spoiler concealed:
// reveal memory goes with the teardown, and the feed is drawn from
// scratch), and nothing of the outbox (no Unsent, no unsent rows), and no
// overlay opens. A refusal gates the page at once, before the store has
// classified it (a lock or a removal); the banner waits for that.
let sessionLocked = false;
let lockedMedia = { call: false, share: false, listenOnly: false, expired: false };
let lockedPlace = null;
let lockedByExpiry = false;
let sessionExpiryTimer = 0;
let sessionExpiryTarget = null;
function clearSessionExpiry() {
  clearTimeout(sessionExpiryTimer);
  sessionExpiryTimer = 0;
  sessionExpiryTarget = null;
}
function hasActiveShare() {
  return !!(share?.active && (share.active.live || share.active.peer || share.active.nativePending));
}
function checkSessionExpiry(expectedStore = store) {
  const target = sessionExpiryTarget;
  if (!target || !store || store !== target.store || (expectedStore && store !== expectedStore) || sessionLocked) return false;
  if (Date.now() < target.expiresAt) return false;
  const { token, pin } = store;
  clearSessionExpiry();
  lockedByExpiry = true;
  lockSession(true);
  try { sessionStorage.removeItem(sessionKey); } catch {}
  forgetRememberedSession(token).catch(() => {});
  if (navigator.onLine) retireUnusedSession(token, pin);
  return true;
}
function scheduleSessionExpiry(current, expiresAt) {
  clearSessionExpiry();
  if (!current || !Number.isFinite(expiresAt) || current.view) return;
  sessionExpiryTarget = { store: current, expiresAt };
  const arm = () => {
    const target = sessionExpiryTarget;
    if (!target || store !== target.store || sessionLocked) return;
    const remaining = target.expiresAt - Date.now();
    if (remaining <= 0) {
      checkSessionExpiry(target.store);
      return;
    }
    sessionExpiryTimer = setTimeout(arm, Math.min(remaining, 2_147_483_647));
  };
  arm();
}
function serverExpiryMs(signedIn) {
  if (Number.isFinite(signedIn?.expires_at_ms)) return signedIn.expires_at_ms;
  if (Number.isFinite(signedIn?.expires_at)) return signedIn.expires_at * 1000;
  return null;
}
const canRememberBrowserDevice = () => !window.__noiseDesktop && !entryBlocked;
// W201: the installed web app is the person's own. It keeps the account
// without asking; a browser tab asks (W108).
const installedWebApp = () => !window.__noiseDesktop && !isMacApp() && (navigator.standalone === true || matchMedia('(display-mode: standalone)').matches);
const remembers = (box) => canRememberBrowserDevice() && (installedWebApp() || $(box).checked);
// The installed app saves a protected credential. Native apps keep their
// own storage and use the same host deadline, including after a reset.
function signInPolicy(result, remember) {
  return {
    remember: remember ? 'save' : 'clear',
    expiresAt: remember || window.__noiseDesktop ? serverExpiryMs(result) : null,
  };
}
function syncRememberFields() {
  if (isMacApp()) {
    if (keychainUnavailable || joining) $('submit-login').removeAttribute('aria-describedby');
    else $('submit-login').setAttribute('aria-describedby', 'mac-session-note');
    $('mac-keychain').hidden = $('mac-options').hidden = joining || !keychainUnavailable;
    $('submit-login').textContent = joining ? 'Continue' : keychainUnavailable ? 'Sign in for this launch' : 'Sign in';
  }
  const asks = canRememberBrowserDevice() && !installedWebApp();
  const showLogin = !joining && asks;
  $('login-remember-field').hidden = !showLogin;
  $('login-remember').disabled = !showLogin;
  if (!showLogin) $('login-remember').checked = false;
  const showReauth = !!settings?.me?.username && asks;
  $('reauth-remember-field').hidden = !showReauth;
  $('reauth-remember').disabled = !showReauth;
  if (!showReauth) $('reauth-remember').checked = false;
}
function syncSessionBanner() {
  $('session-banner-text').textContent = sessionLockCopy(lockedMedia).banner;
}
function enterLock() {
  if (sessionLocked) return false;
  sessionLocked = true;
  const expiredNow = lockedByExpiry || (
    !!sessionExpiryTarget &&
    store === sessionExpiryTarget.store &&
    Date.now() >= sessionExpiryTarget.expiresAt
  );
  clearSessionExpiry();
  lockedPlace = feedPlace();
  const endedCall = !!(media?.call || media?.pendingMove);
  const endedListenOnly = !!(media?.call ? media.call.listening : media?.pendingMove?.mode === 'listen');
  const endedShare = hasActiveShare();
  lockedMedia = { call: endedCall, share: endedShare, listenOnly: endedListenOnly, expired: expiredNow };
  media?.releaseVoiceKey?.();
  if (isMacApp()) window.noiseMac.request('sessionExpired').catch(() => {});
  syncSessionBanner();
  if (store?.token) {
    // Windows retires this sign-in and its offline client, keeping the Noise ID link.
    if (!isMacApp() || lockedByExpiry) window.__noiseDesktop?.discardExpiredSession?.(store.token).catch(() => {});
    forgetGuest(store.token).catch(() => {});
    forgetRememberedSession(store.token).catch(() => {});
  }
  $('me-controls').hidden = true;
  $('user-status').textContent = 'Signed out';
  $('me-strip').dataset.presence = 'offline';
  remoteVoice = null;
  voiceStatusKnown = false;
  drawVoiceTransfer();
  cancelCompression();
  mgmt?.reset();
  clearTimeout(inviteRowTimer);
  // A refusal can arrive on a chat request while media is still connected.
  // Stop local devices and peers immediately, including a separate share.
  // A fresh sign-in constructs new controllers. Keep the offline store open.
  rosterRequest = null;
  lastOnlineMembers = [];
  drawOnlineMembers([], 'Sign in to see who is online.');
  channelsView = { store: null, signature: '', groups: [] };
  for (const group of $('channels').querySelectorAll('.live-room')) {
    group.querySelector('.room-members')?.remove();
    const join = group.querySelector('.voice-channel');
    join?.querySelector('.channel-meta')?.remove();
    if (join) join.setAttribute('aria-pressed', 'false');
  }
  settings?.close();
  share?.close();
  media?.close();
  syncWorkspaceChrome();
  // Nothing can be sent from here, also while the refusal is classified;
  // the draft stays in the composer.
  $('message').disabled = true;
  drawDraftFiles();
  teardownSession();
  syncUnsent([]);
  $('feed').replaceChildren();
  rescueFocus();
  // Nothing more reaches the host from here until a fresh sign-in: live
  // updates and refreshes stop.
  eventLoopCancel?.abort();
  eventLoopCancel = null;
  // Nor does the offline view ask again (its banner and its retries).
  syncOfflineBanner();
  // Private channels and DMs show no counts while locked.
  closeNotifyMenu();
  paintUnread();
  publishUnread();
  return true;
}
function authServer(prefix, name) {
  $(prefix + '-mark').textContent = serverInitials(name || location.hostname);
  $(prefix + '-name').textContent = name || '';
  $(prefix + '-host').textContent = location.host;
}
function signInError(error) {
  return error?.name === 'TimeoutError' ? 'The server took too long to sign you in.' : errorMessage(error);
}
function passwordSignIn(username, password, pin, { remember = false } = {}) {
  // The host spends an attempt even when busy. Retry at most twice,
  // always with the same credentials and the verified key when available.
  // Windows already persists sign-ins in its protected store. Request the
  // same fixed deadline there so a restart or offline launch respects it.
  const command = { op: 'sign_in', username, password };
  if (remember || window.__noiseDesktop) command.remember_device = true;
  return retryBusy(() => NoiseOffline.request('account', command, { pin }), 3);
}
function signInAgain() {
  if (!sessionLocked || !store || $('reauth').open) return;
  const username = settings?.me?.username;
  authServer('reauth', serverProfile.name);
  $('reauth-title').textContent = username ? 'Sign in again as ' + username : 'Join again with an invite';
  const note = sessionLockCopy(lockedMedia).reauthNote;
  $('reauth-note').textContent = note;
  $('reauth-note').hidden = !note;
  $('reauth-user').value = username || '';
  $('reauth-forgot').hidden = !username;
  $('reauth-field').hidden = $('reauth-password').disabled = !username;
  // Intentionally off by default on reauth for safety on shared devices.
  $('reauth-remember').checked = false;
  syncRememberFields();
  $('reauth-submit').textContent = username ? 'Sign in' : 'Use another invite link';
  $('reauth-status').textContent = username ? '' : 'Guest sessions have no password. A new membership starts without your drafts.';
  $('reauth').showModal();
  $(username ? 'reauth-password' : 'reauth-submit').focus();
}
function leaveLockedAccount(guest) {
  dropSession(store?.token, { clearRemembered: true });
  loginScreen();
  entryMode(guest);
  $('username').value = '';
  $(guest ? 'invite-link' : 'username').focus();
}
$('reauth-switch').onclick = () => leaveLockedAccount(false);
$('reauth-close').onclick = () => $('reauth').close();
$('reauth').onclose = () => { $('reauth-password').value = ''; $('reauth-remember').checked = false; };
$('reauth').oncancel = event => {
  if ($('reauth-submit').disabled || forgotLock) event.preventDefault();
  if (forgotLock && !forgotPending && !$('forgot-back').disabled) $('forgot-back').click();
};
$('reauth-form').onsubmit = async event => {
  event.preventDefault();
  if (!sessionLocked || !store || $('reauth-submit').disabled) return;
  const username = settings?.me?.username;
  if (!username) return leaveLockedAccount(true);
  const locked = store, attempt = ++sessionAttempt;
  const active = () => store === locked && sessionLocked && $('reauth').open;
  const remember = remembers('reauth-remember');
  $('reauth-forgot').disabled = $('reauth-submit').disabled = $('reauth-switch').disabled = $('reauth-close').disabled = $('reauth-remember').disabled = true;
  $('reauth-password').readOnly = true;
  $('reauth-submit').textContent = 'Sign in';
  $('reauth-status').textContent = 'Signing in…';
  try {
    const signedIn = await passwordSignIn(username, $('reauth-password').value, locked.pin, { remember });
    if (!active() || attempt !== sessionAttempt) {
      retireUnusedSession(signedIn.token, locked.pin);
      return;
    }
    await connect(signedIn.token, locked.pin, attempt, active, null, locked, signInPolicy(signedIn, remember));
  } catch (error) {
    if (!active() || attempt !== sessionAttempt) return;
    $('reauth-status').textContent = error.message === 'invalid_credentials' ? 'Check your password and try again.' : signInError(error);
    if (error.name === 'TimeoutError') $('reauth-submit').textContent = 'Try again';
    $('reauth-password').focus();
    $('reauth-password').select();
  } finally {
    $('reauth-password').readOnly = false;
    $('reauth-forgot').disabled = $('reauth-submit').disabled = $('reauth-switch').disabled = $('reauth-close').disabled = false;
    syncRememberFields();
  }
};
$('session-signin').addEventListener('click', signInAgain);
// `banner`: the lock is classified (not a removal); the banner offers
// the sign-in.
function lockSession(banner = true) {
  const entered = enterLock();
  if (banner) { syncSessionBanner(); $('session-banner').hidden = false; offerPrimary(); }
  if (entered) renderFeed().catch(() => {});
}
function dropSession(token = store?.token, { clearRemembered = false, keepIdentity = false } = {}) {
  if (clearRemembered) {
    forgetGuest(null).catch(() => {});
    forgetRememberedSession(null).catch(() => {});
  } else if (token) {
    forgetGuest(token).catch(() => {});
    forgetRememberedSession(token).catch(() => {});
  }
  try {
    sessionStorage.removeItem(sessionKey);
  } catch {}
  // The host can expire a saved login before the local clock does. Retire
  // only that credential, just as on local expiry. An explicit sign-out
  // or membership removal still clears the server's local identity link.
  const desktop = window.__noiseDesktop;
  if (isMacApp()) {
    media?.releaseVoiceKey?.();
    // The host clears only this token, including an in-memory sign-in
    // after a failed write. A prior, unreadable token stays untouched.
    if (!token) return;
    if (keepIdentity) {
      desktop.discardExpiredSession(token).catch(() => {});
      window.noiseMac.request('sessionExpired').catch(() => {});
    } else {
      desktop.clearSession(token).then(cleared => {
        if (cleared === true && !store && !keychainUnavailable) setMacAccountHint();
      }).catch(() => {
        if (!store) $('login-status').textContent = 'Couldn’t remove the saved sign-in. Unlock Keychain and try again.';
      });
    }
    return;
  }
  if (keepIdentity && token && desktop?.discardExpiredSession) {
    desktop.discardExpiredSession(token).catch(() => {});
  } else {
    desktop?.clearSession?.().catch(() => {});
  }
}
// Only a saved sign-in can take this path. A pin supplied with an invite
// says nothing about the credential kept for this server.
function retireChangedPin({ token, pin }) {
  dropSession(token, { keepIdentity: true });
  return NoiseOffline.refusedAtStart(token, pin, 'server_identity_changed').catch(() => {});
}
function errorMessage(error) {
  if (isBusy(error)) return 'The server is busy. Try again shortly.';
  if (/^HTTP 5\d\d$/.test(error?.message)) return 'The server isn’t answering right now. Try again in a moment.';
  if (unreachable(error)) return 'Can’t reach the server. Check your connection and try again.';
  const messages = {
    invalid_credentials: 'Check your username and password.',
    'conflict:no_account': 'Guests don’t have a password yet. Create an account first.',
    'conflict:voice_share_channel': 'Your call and screen share must be in the same channel.',
    'conflict:username_taken': 'That username is already taken.',
    'conflict:invite_limit': 'Active invite limit reached. Revoke an unused invite first.',
    'conflict:account_exists': 'You already have an account. Sign in with it.',
    'conflict:already_bootstrapped': 'This server already has an owner. Sign in instead.',
    'conflict:join_secret_used': 'This invite link was already used here. Sign in, or ask for a new link.',
    'conflict:not_in_voice': 'They are not in a voice channel any more.',
    'conflict:emoji_exists': 'An emoji with that name already exists.',
    'conflict:emoji_limit': 'Server emoji limit reached. Remove one first.',
    'conflict:dm_redirected': 'This conversation moved to another server.',
    unsupported_codec: 'This browser and server couldn’t agree on a video codec.',
    track_busy: 'That was just taken. Try again.',
    insufficient_space: 'The server is out of space.',
    file_too_large: 'That file is too large for this server.',
    request_too_large: 'That is too large for this server.',
    forbidden: 'You don’t have permission to do that.',
    not_found: 'That no longer exists.',
    'conflict:soundboard_limit': 'Server soundboard clip limit reached.',
    'conflict:soundboard_clip_too_large': 'Encoded clip exceeds the 4 MB limit.',
    'conflict:soundboard_storage_limit': 'Server soundboard storage limit reached.',
    'invalid_input:new_password': 'New password must be at least 8 characters.',
    'invalid_input:username': 'Choose a username (3–32 characters).',
    banned: 'This account is banned from this server.',
    rate_limited: 'Too many attempts. Try again in a few seconds.',
    server_busy: 'The server is busy. Try again shortly.',
    invite_unavailable: 'This invite has expired, was revoked, or has no uses left.',
    server_identity_changed: 'This server’s identity has changed. Check with the server owner.',
    'invalid Noise response': 'The server returned an unexpected response. Check the server address and try again.',
    'sign in again': 'Sign in again to read your channels on this device.',
    'session refused': 'Sign in again to read your channels on this device.',
    'session revoked': 'Sign in again to read your channels on this device.',
    unauthenticated: 'Sign in again to read your channels on this device.',
    'Failed to fetch': 'Can’t reach the server. Check your connection and try again.',
  };
  if (Object.hasOwn(messages, error.message)) return messages[error.message];
  // A bare code (conflict:x) is no sentence: say what to do.
  if (/^[a-z][a-z0-9_]*(:[a-z0-9_]+)*$/.test(error.message)) {
    const [kind, field] = error.message.split(':');
    if (kind === 'invalid_input' && field) return 'Check the ' + field.replaceAll('_', ' ') + ' and try again.';
    return 'The server couldn’t do that. Try again.';
  }
  return error.message;
}
const REMOVED = 'You are no longer a member of this server.';
function handleError(error, current) {
  if (current !== store || current?.closed) return;
  // A request of an epoch a sign-in ended (offline.mjs): nothing to say.
  if (error?.name === 'AbortError') return;
  // The host refused this session (also through a request that did not go
  // through the store): the store's one refusal path gates the page, then
  // classifies it, a removal ('removed': the sign-in screen) or a lock
  // ('locked': the banner). Already classified, it does nothing again.
  if (error.message === 'member_removed' || error.message === 'unauthenticated') {
    // The session the refused request was made with, when the store knows
    // it (error.session); null: not this store's session (a new token).
    current?.refusedSession(error.message, error.session).catch(() => {});
  // A send or sync refused by the store while it classifies a refusal: its
  // 'locked' or 'removed' follows.
  } else if (error.message === 'session refused') {
    return;
  } else if (error.message === 'signed out') {
    // Signed out, or taken over by a fresh sign-in elsewhere: a full
    // teardown and the sign-in screen.
    dropSession();
    loginScreen('Your session has ended. Sign in again.');
  // The profile is locked: the page stays, locked (public history
  // readable, private history and the outbox locked), with a banner to
  // sign in again.
  } else if (['sign in again', 'session revoked'].includes(error.message)) {
    lockSession();
  } else
    status(
      navigator.onLine && !current?.offlineView ? errorMessage(error) : 'Offline · Messages stay queued on this device.',
    );
}

// Layouts come from shell.js (body[data-layout], breakpoints in tokens.css).
// Members are a drawer below "regular"; the channel sidebar below "compact",
// and at compact while search is open (its results take the members'
// place, and the feed keeps room for the result in context and its keys).
const PEOPLE_DRAWER = ['compact', 'narrow', 'phone'];
const NAV_DRAWER = ['narrow', 'phone'];
const currentLayout = () => window.NoiseShell?.layout() ?? document.body.dataset.layout;
const navIsDrawer = () => NAV_DRAWER.includes(currentLayout()) || (document.body.hasAttribute('data-search-drawer') && document.body.dataset.search === 'open');
function isNarrowRoster() {
  return PEOPLE_DRAWER.includes(currentLayout());
}

function syncRosterVisibility() {
  const narrow = isNarrowRoster();
  if (narrow) {
    document.body.dataset.rosterCollapsed = 'false';
    const open = document.body.dataset.peopleOpen === 'true';
    $('people-toggle').classList.toggle('is-active', open);
    $('people-toggle').setAttribute('aria-pressed', String(open));
    $('people-toggle').setAttribute('aria-expanded', String(open));
  } else {
    document.body.dataset.peopleOpen = 'false';
    // An open thread takes the members pane's place (work package 6).
    const collapsed = !rosterOpenDesktop || !!media?.theater || threadView.root != null;
    document.body.dataset.rosterCollapsed = String(collapsed);
    // Search's results take the members pane's place: it is not shown.
    const shown = !collapsed && !search.covers();
    $('people-toggle').classList.toggle('is-active', shown);
    $('people-toggle').setAttribute('aria-pressed', String(shown));
    $('people-toggle').setAttribute('aria-expanded', String(shown));
  }
}

// What covers the conversation is modal, and what it covers is inert. One
// manager, the only place `inert` is set on the page's regions: the
// surfaces open now (the channel drawer, the members drawer, search's sheet
// of results on narrow windows and phones), stacked in the order they
// opened; the one on top is interactive and everything under it is inert
// (a lower surface too). The sheet keeps only itself, the window's caption
// buttons and the page's alerts in reach. Modal dialogs make the page inert
// by themselves (`showModal`). Called whenever one of them opens or closes,
// and on every layout change.
const coverStack = [];
// Every popover and picker open (the emoji, GIF and sound pickers, the
// menus, a member card): closed when a surface that covers the page opens,
// or search is asked for (one active surface).
function closePopovers() {
  for (const box of document.querySelectorAll('[popover]:popover-open')) { try { box.hidePopover(); } catch {} }
}
function syncCovered() {
  const open = { nav: document.body.dataset.navOpen === 'true', people: document.body.dataset.peopleOpen === 'true', sheet: search.sheet() };
  let opened = false;
  for (const [k, on] of Object.entries(open)) {
    const at = coverStack.indexOf(k);
    if (on && at < 0) { coverStack.push(k); opened = true; }
    else if (!on && at >= 0) coverStack.splice(at, 1);
  }
  // A surface that covers the page, opened now, goes over what was open:
  // a popover shown before it closes (it would stay above it otherwise).
  if (opened) closePopovers();
  const top = coverStack.at(-1) ?? null;
  if (top) document.body.dataset.cover = top;
  else delete document.body.dataset.cover;
  const rail = document.querySelector('.server-rail'), main = document.querySelector('.conversation');
  // The thread pane as a drawer or phone sheet (work package 6) covers like
  // the members drawer while nothing else is on top.
  const thread = threadCovers();
  const covered = top === 'nav' ? [main, $('statusline')]
    : top === 'people' || (!top && thread) ? [rail, $('navigation'), $('channel-head'), $('conversation-main'), $('statusline')]
    : top === 'sheet' ? [rail, $('navigation'), $('split-left'), $('channel-head'), $('conversation-main'), $('statusline')]
    : $('chat-panel').ariaModal === 'true' ? [rail, $('navigation'), $('split-left'), $('channel-head'), $('room-media'), $('voice-transfer'), $('statusline')] : [];
  for (const el of [rail, main, $('navigation'), $('split-left'), $('channel-head'), $('conversation-main'), $('room-media'), $('voice-transfer'), $('statusline')]) el.inert = covered.includes(el);
  // The thread pane: a named complementary landmark beside the channel; a
  // modal dialog as the drawer or phone sheet. The role follows the layout
  // in place (focus stays where it is).
  const pane = $('thread-pane');
  if (thread) { pane.setAttribute('role', 'dialog'); pane.setAttribute('aria-modal', 'true'); }
  else { pane.removeAttribute('role'); pane.removeAttribute('aria-modal'); }
  // What shows of the feed changed (search's In view).
  window.dispatchEvent(new Event('noise:covered'));
}
// An open drawer is modal: focus moves into it, what it covers is inert, and
// closing it returns focus to where it was (or to the button that opens it).
let drawerReturn = null;
function setDrawer(side) {
  if (side === 'nav' && !navIsDrawer()) side = null;
  if (side === 'people' && !PEOPLE_DRAWER.includes(currentLayout())) side = null;
  const was = document.body.dataset.navOpen === 'true' ? 'nav' : document.body.dataset.peopleOpen === 'true' ? 'people' : null;
  document.body.dataset.navOpen = String(side === 'nav');
  document.body.dataset.peopleOpen = String(side === 'people');
  syncInboxMode();
  $('nav-toggle').setAttribute('aria-expanded', String(side === 'nav'));
  $('nav-toggle').hidden = !store;
  syncCovered();
  syncRosterVisibility();
  // The open channel counts again while a drawer covers it.
  if (side !== was) readChanged();
  if (side && side !== was) {
    if (!was) drawerReturn = document.activeElement;
    (side === 'nav' ? (inboxOpen ? inboxFocusTarget() : $('channels').querySelector('[aria-current=page]') || $('nav-close')) : $('people-close')).focus({ preventScroll: true });
  } else if (!side && was) {
    const back = was === 'nav' && search.covers() && $('search-input').checkVisibility() ? $('search-input')
      : drawerReturn?.isConnected && !drawerReturn.closest('[inert]') && drawerReturn.checkVisibility?.() ? drawerReturn
      : was === 'nav' ? $('nav-toggle') : $('people-toggle').checkVisibility() ? $('people-toggle') : $('head-more');
    drawerReturn = null;
    if (document.activeElement === document.body || $(was === 'nav' ? 'navigation' : 'people').contains(document.activeElement)) back?.focus({ preventScroll: true });
  }
}
$('nav-toggle').onclick = () => {
  if (navFoldable()) { toggleNavFold(); return; }
  setDrawer(document.body.dataset.navOpen === 'true' ? null : 'nav');
};
// Watching a stream folds the channel list into the rail, and theater
// always does (mockup voice `sbt`): Ctrl B or the header's button
// brings it back, and that choice is remembered on this device. Folded,
// your avatar and mic state stay on the rail (`rme`).
const NAV_FOLD_KEY = 'noise.navFold.v1';
let navKeep = (() => { try { return localStorage.getItem(NAV_FOLD_KEY) === 'open'; } catch { return false; } })();
const watchingHere = () => !!store && channel?.kind === 'voice' && !!media?.activeViews?.(channel.channel_id)?.length;
const navFoldable = () => watchingHere() && !navIsDrawer() && currentLayout() !== 'phone';
function syncNavFold() {
  const foldable = navFoldable();
  const folded = foldable && (!!media?.theater || !navKeep);
  const was = document.body.dataset.navFolded === 'true';
  document.body.dataset.navFolded = String(folded);
  document.body.dataset.navFoldable = String(foldable);
  const toggle = $('nav-toggle');
  if (foldable) {
    const label = folded ? 'Show channels' : 'Hide channels';
    toggle.setAttribute('aria-label', label);
    toggle.title = document.body.dataset.shortcutHints === 'on' ? label + ' (' + keyLabel('Mod+B') + ')' : label;
    toggle.setAttribute('aria-keyshortcuts', ariaKeys('Mod+B'));
    toggle.setAttribute('aria-expanded', String(!folded));
  } else if (toggle.getAttribute('aria-keyshortcuts')) {
    toggle.setAttribute('aria-label', 'Show channels');
    toggle.title = 'Show channels';
    toggle.removeAttribute('aria-keyshortcuts');
    toggle.setAttribute('aria-expanded', String(document.body.dataset.navOpen === 'true'));
  }
  const me = $('rail-me');
  me.hidden = !folded;
  if (folded && settings?.me) {
    const name = settings.me.display_name || 'You';
    $('rail-me-avatar').replaceChildren(settings.badge('member', profiles.get(settings.me.member_id) || settings.me, name));
  }
  if (folded !== was) {
    // A focused control in the list that folds away hands focus to the toggle.
    if (folded && $('navigation').contains(document.activeElement)) toggle.focus({ preventScroll: true });
    replacePopovers();
  }
}
function toggleNavFold() {
  if (!navFoldable()) return false;
  const folded = document.body.dataset.navFolded === 'true';
  navKeep = folded;
  try { localStorage.setItem(NAV_FOLD_KEY, navKeep ? 'open' : 'fold'); } catch {}
  // Showing the list leaves theater, which is the list folded.
  if (folded && media?.theater) media.setTheater(false);
  syncNavFold();
  return true;
}
$('rail-me-avatar').onclick = () => settings?.open('profile');
$('rail-mic').onclick = () => $('me-mute').click();
document.addEventListener('keydown', (e) => {
  if (e.defaultPrevented || (e.key !== 'b' && e.key !== 'B')) return;
  if (!(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey || composing(e) || overlayOpen()) return;
  if (toggleNavFold()) e.preventDefault();
});
window.addEventListener('noise:layout', () => { if (store) queueMicrotask(syncNavFold); });
// Whether the last input was a pointer or the keyboard (the stage's ring).
document.addEventListener('pointerdown', () => { document.documentElement.dataset.input = 'pointer'; }, true);
// design: slider. Snap a pointer within one step of unity before any linked
// control sees the change. Arrow keys and assistive actions keep every step.
const levelDrags = new Map();
document.addEventListener('pointerdown', e => {
  if (e.target.matches?.('input[type="range"][max="200"]') && e.button === 0) levelDrags.set(e.pointerId, e.target);
}, true);
for (const type of ['pointerup', 'pointercancel']) document.addEventListener(type, e => levelDrags.delete(e.pointerId), true);
window.addEventListener('blur', () => levelDrags.clear());
document.addEventListener('input', e => {
  if (levelDrags.size && [...levelDrags.values()].includes(e.target) && Math.abs(e.target.valueAsNumber - 100) <= 5) e.target.value = '100';
}, true);
document.addEventListener('keydown', (e) => { if (!e.repeat && !['Shift', 'Control', 'Alt', 'Meta'].includes(e.key)) document.documentElement.dataset.input = 'keyboard'; }, true);
$('nav-close').onclick = () => setDrawer();
for (const scrim of ['drawer-scrim', 'people-scrim']) $(scrim).onclick = () => setDrawer();
$('people-toggle').onclick = async () => {
  // Search has the members pane's place (the mockup): asking for the
  // members closes search (as Esc does) and shows them, focus on this
  // toggle (or in the drawer).
  if (search.covers()) {
    const toggle = $('people-toggle');
    await search.close(false);
    if (search.covers()) return;
    if (isNarrowRoster()) setDrawer('people');
    else {
      if (media?.theater) media.setTheater(false);
      rosterOpenDesktop = true;
      syncRosterVisibility();
      if (usable(toggle)) toggle.focus({ preventScroll: true });
    }
    return;
  }
  // The thread pane sits where Members does: Members takes the place back.
  if (threadView.root != null && !isNarrowRoster()) {
    closeThread({ focus: false });
    rosterOpenDesktop = true;
    syncRosterVisibility();
    return;
  }
  if (isNarrowRoster()) {
    const open = document.body.dataset.peopleOpen !== 'true';
    setDrawer(open ? 'people' : null);
  } else if (media?.theater) {
    media.setTheater(false);
    rosterOpenDesktop = true;
    syncRosterVisibility();
  } else {
    rosterOpenDesktop = !rosterOpenDesktop;
    syncRosterVisibility();
  }
};
$('people-close').onclick = () => setDrawer();
$('side-invite').onclick = () => $('invite-friend').click();
// The phone header's Invite (mockup mobile: the header's one action), shown
// to those who may invite, as the sidebar's.
$('head-invite').onclick = (e) => {
  if (channel?.kind === 'voice' && mgmt) mgmt.openInviteMenu(e.currentTarget, channel.channel_id);
  else $('invite-friend').click();
};
// Header actions. Threads and pins open their lists (work package 6);
// search answers its own hook (work package 5). A hook dispatches a
// cancelable event; unhandled, it says so.
const comingSoon = { search: 'Message search' };
for (const id of ['head-threads', 'head-pins', 'head-search']) {
  const control = $(id);
  control.onclick = () => {
    const hook = control.dataset.hook;
    // Folded into More at compact widths: the list opens under More.
    const anchor = control.getClientRects().length ? control : $('head-more');
    if (hook === 'threads') { openThreadsMenu(anchor); return; }
    if (hook === 'pins') { openPinsMenu(anchor); return; }
    const unhandled = window.dispatchEvent(new CustomEvent('noise:' + hook, { cancelable: true, detail: { channel: channel?.channel_id ?? null } }));
    if (unhandled) status(comingSoon[hook] + ' arrive in a later update.');
  };
}
// The bell: this channel's notification menu (folded into More at compact
// widths, where the menu opens under More instead).
$('head-notifications').onclick = () => {
  if (!channelSupportsChat(channel)) return;
  const bell = $('head-notifications');
  const anchor = [bell, $('head-more'), $('voice-chat-toggle'), $('channel-name')].find(el => el.getClientRects().length);
  if (anchor) openNotifyMenu(channel, anchor);
};
// The measured header excludes any native caption padding. Observe the actual
// column so both splitters, pointer changes and pane switches use one rule.
function bindChannelHeader() {
  const head = $('channel-head'), topic = $('channel-topic'), name = $('channel-name');
  const toggle = $('topic-toggle'), details = $('topic-details');
  const open = () => details.matches(':popover-open');
  function place() {
    if (open()) placePopup(details, { anchor: toggle.getBoundingClientRect(), side: 'above-left', capHeight: true });
  }
  toggle.popoverTargetElement = details;
  details.addEventListener('beforetoggle', e => {
    toggle.setAttribute('aria-expanded', String(e.newState === 'open'));
    if (e.newState === 'open') {
      details.firstElementChild.textContent = name.textContent;
      details.lastElementChild.textContent = topic.textContent;
    }
  });
  details.addEventListener('toggle', place);
  document.addEventListener('focusin', e => {
    if (open() && e.target !== toggle && !details.contains(e.target)) details.hidePopover();
  });
  followViewport(place);
  function fit() {
    const {layout, channelKind, search, chrome} = document.body.dataset;
    const desktop = layout !== 'phone' && channelKind === 'text';
    const touch = desktop && coarsePointer.matches && !search;
    const active = document.activeElement;
    const width = head.getBoundingClientRect().width - parseFloat(getComputedStyle(head).paddingRight) + cssPx('--sp-4', 8);
    const folded = desktop && (width < 520 || layout === 'compact' || layout === 'narrow');
    const label = desktop && width >= (touch ? 560 : 520);
    head.toggleAttribute('data-fold', folded);
    head.toggleAttribute('data-icon', desktop && !label);
    head.toggleAttribute('data-touch', touch);
    if (desktop) head.style.setProperty('--usable', width + 'px');
    if (folded && active.matches('#head-threads, #head-pins, #head-notifications')) $('head-more').focus({preventScroll: true});
    if (desktop && !folded && active === $('head-more')) $('head-threads').focus({preventScroll: true});
    if (layout === 'phone' && active === $('head-search')) $('head-more').focus({preventScroll: true});
    // Private-channel and direct-message labels are not channel topics.
    toggle.hidden = !touch || !topic.textContent || typeof channel?.topic !== 'string' || !channel.topic.trim();
    // The trigger's description already exposes the full text.
    if (toggle.hidden) topic.removeAttribute('aria-hidden');
    else topic.setAttribute('aria-hidden', 'true');
    if (open() && (toggle.hidden || details.firstElementChild.textContent !== name.textContent ||
        details.lastElementChild.textContent !== topic.textContent)) details.hidePopover();
    if (touch) {
      // W41: the flex item gives the channel name first refusal. Measure
      // remaining text space after its divider and the W43 drag reserve.
      const style = getComputedStyle(topic);
      const room = $('head-actions').getBoundingClientRect().left - name.getBoundingClientRect().right
        - (chrome === 'custom' ? cssPx('--tap', 44) : cssPx('--sp-4', 8))
        - parseFloat(getComputedStyle(topic.parentElement).columnGap)
        - parseFloat(style.paddingLeft) - parseFloat(style.borderLeftWidth);
      const show = label && !!topic.textContent && (room >= 96 || topic.scrollWidth - parseFloat(style.paddingLeft) <= room);
      head.toggleAttribute('data-preview', show);
      if (!show) toggle.style.width = name.parentElement.getBoundingClientRect().width + 'px';
      else toggle.style.removeProperty('width');
    }
    place();
  }
  const observer = new ResizeObserver(fit);
  for (const el of [head, name, topic, $('head-actions')]) observer.observe(el);
  new MutationObserver(fit).observe(head.querySelector('.channel-identity'), {childList:true, subtree:true, characterData:true});
  new MutationObserver(fit).observe(document.body, {attributes:true, attributeFilter:['data-layout','data-channel-kind','data-search','data-chrome']});
  coarsePointer.addEventListener('change', fit);
  document.fonts.addEventListener('loadingdone', fit);
  fit();
}
// At compact widths the header's secondary actions fold into "More", and on
// a voice stage so does the Grid / Focus switcher (mockup sizes s3).
// The compact voice header's "Layout" opens the same menu with only the
// two layouts (menuitemradio: the checked one is the current layout).
let headMenuAnchor = 'head-more';
$('head-more').onclick = () => openHeadMenu($('head-more'), false);
function openHeadMenu(anchor, layoutOnly) {
  const menu = $('head-menu');
  if (menu.matches(':popover-open')) { const same = headMenuAnchor === anchor.id; menu.hidePopover(); if (same) return; }
  headMenuAnchor = anchor.id;
  const left = $('stage-view-grid').querySelector('span').textContent;
  const views = !layoutOnly || $('stage-view-switcher').hidden ? [] : [['stage-view-grid', left.toLowerCase(), left], ['stage-view-stream', 'focus', 'Focus']].map(([id, symbol, label]) => {
    const item = element('button', '', 'menu-item');
    item.type = 'button';
    item.setAttribute('role', 'menuitemradio');
    item.setAttribute('aria-checked', String($(id).getAttribute('aria-pressed') === 'true'));
    if ($(id).disabled) item.setAttribute('aria-disabled', 'true');
    item.append(svgUse(symbol, 's'), element('span', label));
    item.onclick = () => { if ($(id).disabled) return; menu.hidePopover(); $(id).click(); };
    return item;
  });
  // On a phone Members is here too: the header keeps the mockup's Invite.
  const phoneMembers = document.body.dataset.layout === 'phone' ? [['people-toggle', 'users', 'Members']] : [];
  const actions = layoutOnly ? [] : [
    ...($('head-search').checkVisibility() ? [] : [['head-search', 'search', 'Search messages']]),
    ...phoneMembers,
    ['head-threads', 'thread', 'Threads'],
    ['head-pins', 'pin', 'Pinned messages'],
    ['head-notifications', 'bell', 'Notification settings'],
  ].map(([id, symbol, label]) => {
    const item = element('button', '', 'menu-item');
    item.type = 'button';
    item.setAttribute('role', 'menuitem');
    item.dataset.ctl = 'head-menu:' + id;
    // Notification settings opens the notification menu (under More).
    if ($(id).hasAttribute('aria-haspopup')) {
      item.setAttribute('aria-haspopup', $(id).getAttribute('aria-haspopup'));
      item.setAttribute('aria-expanded', 'false');
    }
    if ($(id).getAttribute('aria-disabled') === 'true') item.setAttribute('aria-disabled', 'true');
    item.append(svgUse(symbol, 's'), element('span', label));
    item.onclick = () => { menu.hidePopover(); $(id).click(); };
    return item;
  });
  const items = [...views.filter((v) => v.tagName === 'BUTTON'), ...actions];
  menu.replaceChildren(...views, ...actions);
  menu.setAttribute('aria-label', layoutOnly ? 'Layout' : 'More channel actions');
  // Through the page's surface manager, from the control that opened it
  // (More or the call's Layout): that one says expanded while it is open
  // (a handoff from More's items included) and gets focus back.
  surfaceOpened(menu, anchor);
  showFrom(menu, anchor);
  // Under its button, and again there when the layout moves the button.
  menu.placeAgain = placeHeadMenu;
  placeHeadMenu();
  (items.find(i => i.getAttribute('aria-checked') === 'true') || items[0]).focus();
}
// Under its trigger, right edges aligned, inside the visible part of the
// page; above it when it fits there and not below; no taller than the view
// (it scrolls inside). Placed again when the window or the visual viewport
// changes size (rc.4 owner feedback: menus that left the window).
function placeHeadMenu() {
  const menu = $('head-menu');
  if (!menu.matches(':popover-open')) return;
  const anchor = $(headMenuAnchor);
  if (!anchor?.getClientRects().length) { menu.hidePopover(); return; }
  placePopup(menu, { anchor: anchor.getBoundingClientRect(), capHeight: true });
}
$('head-menu').addEventListener('keydown', (e) => {
  if (!['ArrowDown', 'ArrowUp'].includes(e.key)) return;
  const items = [...$('head-menu').querySelectorAll('button')];
  const at = items.indexOf(document.activeElement);
  items[(at + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length]?.focus();
  e.preventDefault();
});
// Notification settings per channel (mockup parts: notif), from the header
// bell or a channel row's context menu: a level (all messages, only
// @mentions, nothing) and a mute (timed or until turned back on). The host
// keeps them per member, so every device follows.
const MUTE_FOR = [[15, 'For 15 minutes'], [60, 'For 1 hour'], [480, 'For 8 hours'], [1440, 'For 24 hours'], ['forever', 'Until I turn it back on']];
const LEVELS = [['all', 'All messages'], ['mentions', 'Only @mentions'], ['nothing', 'Nothing']];
function muteLeft(s) {
  if (!s?.muted) return '';
  if (!s.mutedUntil) return 'until you turn it back on';
  const min = Math.max(1, Math.ceil((s.mutedUntil - Date.now()) / 60_000));
  return min < 60 ? min + ' min left' : min < 1440 ? Math.round(min / 60) + ' h left' : Math.round(min / 1440) + ' d left';
}
function openNotifyMenu(c, anchor, event = null) {
  const menu = $('notify-menu');
  // Only for a channel this page holds a read state of (never one whose
  // access went, decision 11).
  if (!store || !c || sessionLocked || !readStates.has(c.channel_id)) return;
  if (menu.matches(':popover-open') && menu.channelId === c.channel_id && !event) { menu.hidePopover(); return; }
  menu.channelId = c.channel_id;
  menu.anchor = anchor;
  menu.at = event?.clientX ? { x: event.clientX, y: event.clientY } : null;
  // As the row's context menu, its other actions too (mark read, link, edit).
  menu.extras = !!event;
  surfaceOpened(menu, anchor);
  showFrom(menu, anchor);
  drawNotifyMenu(c);
  (menu.querySelector('[aria-checked="true"]') || menu.querySelector('button'))?.focus();
}
// Placed after every draw (the durations are taller than the levels):
// below its anchor or at the pointer, inside the viewport. The menu's
// height is capped at the viewport's; past it, it scrolls.
function placeNotifyMenu() {
  const menu = $('notify-menu');
  if (!menu.matches(':popover-open')) return;
  // Its anchor gone or hidden (the bell folded into More on a narrower
  // window): the menu goes with it, as the header menu does.
  if (!menu.at && !menu.anchor?.getClientRects().length) { menu.hidePopover(); return; }
  placePopup(menu, { anchor: menu.anchor.getBoundingClientRect(), at: menu.at });
}
// The header's menus follow a resized window (a maximize, a narrower
// window, the phone turning) instead of staying where the old size put them.
followViewport(() => { placeHeadMenu(); placeNotifyMenu(); });
// Its row drawn again (the channel list redrawn while it is open): placed by
// the row as drawn now, durations included.
$('notify-menu').addEventListener('noise:reanchor', (e) => {
  e.currentTarget.anchor = e.detail.anchor;
  placeNotifyMenu();
});
function closeNotifyMenu() {
  const menu = $('notify-menu');
  try { if (menu.matches(':popover-open')) menu.hidePopover(); } catch {}
}
// `view`: 'levels' (the level and the mute) or 'mute' (how long).
function drawNotifyMenu(c, view = 'main') {
  const menu = $('notify-menu');
  const s = stateOf(c.channel_id);
  const label = c.isDm ? '@' + c.name : c.kind === 'voice' ? c.name : '#' + c.name;
  const item = (text, { key, role = 'menuitem', checked = null, symbol = '', meta = '', run }) => {
    const b = element('button', '', 'menu-item');
    b.type = 'button';
    b.dataset.key = key;
    b.setAttribute('role', role);
    if (checked != null) b.setAttribute('aria-checked', String(checked));
    if (symbol) b.append(svgUse(symbol, 's'));
    b.append(element('span', text));
    if (meta) b.append(element('small', meta, 'menu-meta'));
    if (checked) b.append(svgUse('check', 'xs menu-check'));
    b.onclick = run;
    return b;
  };
  const sep = () => Object.assign(element('div', '', 'menu-sep'), { role: 'separator' });
  const sub = view !== 'main';
  const heading = view === 'mute' ? 'Mute ' + label : view === 'levels' ? 'Notifications for ' + label : label;
  const items = [element('strong', heading)];
  menu.setAttribute('aria-label', heading);
  const enter = key => {
    drawNotifyMenu(c, key);
    (menu.querySelector('[aria-checked=true]') || menu.querySelectorAll('button')[1])?.focus();
  };
  if (sub) items.push(item('Back', { key:'back', symbol:'left', run: () => {
    drawNotifyMenu(c);
    menu.querySelector('[data-key="' + view + '"]')?.focus();
  } }), sep());
  if (view === 'mute') {
    for (const [value, text] of MUTE_FOR)
      items.push(item(text, { key:'for:' + value, run: () => setNotifications(c, { mute:value === 'forever' ? 'forever' : { minutes:value } }) }));
  } else if (view === 'levels') {
    for (const [value, text] of LEVELS)
      items.push(item(text + (value === 'all' ? ' (default)' : ''), { key:'level:' + value, role:'menuitemradio',
        checked:(s?.level || 'all') === value, run: () => setNotifications(c, { level:value }) }));
  } else {
    if (menu.extras && c.kind === 'voice') {
      const id = c.channel_id;
      const joined = media?.call?.channel === id;
      const openRoom = (fn) => {
        closeNotifyMenu();
        const room = settings.channels.find(x => x.channel_id === id && x.accessible !== false);
        if (!room) return status('That room is no longer available.');
        selectChannel(room); setDrawer();
        fn?.(room);
      };
      if (joined) {
        items.push(item('Return to call', { key:'join', symbol:'vol', run: () => openRoom() }));
        if (media?.call?.listening) {
          items.push(item('Join with mic', { key:'join-mic', symbol:'mic', run: () => openRoom(() => {
            if (media?.call?.channel === id && media.call.listening) media.activateMic(media.call);
          }) }));
        }
      } else {
        items.push(
          item('Join with mic', { key:'join-mic', symbol:'mic', run: () => openRoom(() => media?.joinExplicit(id, 'mic')) }),
          item('Join listening only', { key:'join-listen', symbol:'head', run: () => openRoom(() => media?.joinExplicit(id, 'listen')) }),
          item('Show without joining', { key:'show', symbol:'eye', run: () => openRoom() }),
        );
      }
      if (mgmt) items.push(item('Invite', { key:'invite', symbol:'adduser', run: () => {
        const from = menu.anchor;
        closeNotifyMenu();
        mgmt.openInviteMenu(from, id);
      } }));
      items.push(sep());
    }
    if (menu.extras && channelHasUnread(c)) items.push(item('Mark as read', { key:'read', symbol:'check', run: () => { closeNotifyMenu(); markChannelRead(c); } }));
    if (s?.muted) items.push(item('Unmute ' + label, { key: 'mute', symbol: 'bell', meta: muteLeft(s), run: () => setNotifications(c, { mute: 'off' }) }));
    else {
      const mute = item('Mute', { key:'mute', symbol:'volx', run: () => enter('mute') });
      mute.setAttribute('aria-haspopup', 'menu');
      mute.append(svgUse('right', 'xs menu-next'));
      items.push(mute);
    }
    if (!(menu.extras && c.kind === 'voice')) {
      const levels = item('Notifications', { key:'levels', symbol:'bell', run: () => enter('levels') });
      levels.setAttribute('aria-haspopup', 'menu');
      levels.append(svgUse('right', 'xs menu-next'));
      items.push(levels);
    }
    if (menu.extras) {
      items.push(item('Copy link', { key: 'link', symbol: 'link', run: () => { closeNotifyMenu(); copyText(channelLink(c.channel_id)); } }));
      // Managing it (rc.4): rename, topic, icon, section, order,
      // permissions, delete; the reason when an entry is not available.
      const managing = !c.isDm && mgmt ? mgmt.channelEntries(c) : [];
      if (managing.length) {
        items.push(sep());
        for (const it of managing) {
          if (it === 'sep') { items.push(sep()); continue; }
          const b = item(it.label, { key: it.key, symbol: it.symbol, run: () => {
            if (it.disabled) { status(it.disabled); return; }
            const from = menu.anchor;
            closeNotifyMenu();
            it.run(from?.isConnected ? from : $('channels').querySelector('[data-id="' + c.channel_id + '"]'));
          } });
          if (it.popup) b.setAttribute('aria-haspopup', it.popup);
          if (it.popup === 'menu') b.append(svgUse('right', 'xs menu-next'));
          if (it.danger) b.classList.add('danger');
          if (it.disabled) { b.setAttribute('aria-disabled', 'true'); b.title = it.disabled; b.setAttribute('aria-description', it.disabled); }
          items.push(b);
        }
      } else if (!c.isDm && settings?.pageVisible('server')) {
        const edit = item(c.kind === 'voice' ? 'Edit room' : 'Edit channel', { key: 'edit', symbol: 'edit', run: () => { closeNotifyMenu(); settings.open('server'); } });
        edit.setAttribute('aria-haspopup', 'dialog');
        items.push(edit);
      }
    }
  }
  menu.replaceChildren(...items);
  menu.dataset.view = view;
  menu.dataset.drawn = notifyMenuSignature(s, view, c);
  placeNotifyMenu();
}
const notifyMenuSignature = (s, view, c) => [view, s?.level || 'all', !!s?.muted, muteLeft(s), !!$('notify-menu').extras && channelHasUnread(c), media?.call?.channel === c.channel_id, !!media?.call?.listening].join('|');
// An open menu follows its channel's state wherever it changed (another
// device, the host, a timed mute running out): drawn again from the same
// state as the sidebar, with keyboard focus on the same item, or on the one
// in its place (Mute and Unmute share theirs). The durations go once the
// channel is muted.
function redrawNotifyMenu() {
  const menu = $('notify-menu');
  if (!menu.matches(':popover-open') || menu.channelId == null) return;
  const c = [...(settings?.channels || []), ...dmList].find((x) => x.channel_id === menu.channelId);
  const s = c && stateOf(c.channel_id);
  if (!s) return;
  const view = menu.dataset.view === 'mute' && s.muted ? 'main' : menu.dataset.view;
  if (menu.dataset.drawn === notifyMenuSignature(s, view, c)) return;
  const before = [...menu.querySelectorAll('button')];
  const at = before.indexOf(document.activeElement);
  const key = at >= 0 ? before[at].dataset.key : null;
  drawNotifyMenu(c, view);
  if (at < 0) return;
  const now = [...menu.querySelectorAll('button')];
  (now.find((b) => b.dataset.key === key) || now[Math.min(at, now.length - 1)])?.focus();
}
async function setNotifications(c, change) {
  const current = store;
  closeNotifyMenu();
  try {
    const gen = accessGen;
    const reply = await current.host('history', { op: 'set_notifications', channel_id: c.channel_id, ...change });
    if (current !== store) return;
    applyReadStates([reply?.read], { gen });
    const label = (c.isDm ? '@' : '#') + c.name;
    status(change.mute === 'off' ? label + ' unmuted.' : change.mute ? label + ' muted.' : label + ': ' + LEVELS.find(([v]) => v === change.level)[1].toLowerCase() + '.');
  } catch (e) {
    handleError(e, current);
  }
}
$('notify-menu').addEventListener('keydown', (e) => {
  const menu = $('notify-menu');
  const items = [...menu.querySelectorAll('button')];
  const at = items.indexOf(document.activeElement);
  const c = [...(settings?.channels || []), ...dmList].find((x) => x.channel_id === menu.channelId);
  if (e.key === 'ArrowRight' && document.activeElement?.hasAttribute('aria-haspopup')) document.activeElement.click();
  else if (e.key === 'ArrowLeft' && c && menu.dataset.view !== 'main') menu.querySelector('[data-key=back]')?.click();
  else if (['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) {
    const next = e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : (at + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
    items[next]?.focus();
  } else return;
  e.preventDefault();
});

// Context menus (feedback-1): right-click, a long press on touch, and
// Shift F10 or the Menu key on a focused control. Messages open their More
// menu and channels their notification menu, at the pointer; people and
// images open this one. Text fields, links and selected text keep the
// browser's own menu.
// `entries`: { symbol, label, run(opener), key, popup, danger }, 'sep', or a
// node (the volume row).
const pointAt = (e) => (e && (e.clientX || e.clientY) ? { x: e.clientX, y: e.clientY } : null);
function placeMenuAt(menu, anchor, at) {
  const view = visibleView(), edge = cssPx('--pop-edge', 8), gap = cssPx('--pop-gap', 6);
  const w = menu.offsetWidth, h = menu.offsetHeight;
  const r = anchor?.isConnected ? anchor.getBoundingClientRect() : null;
  let left = at ? at.x : r ? r.left : view.left + edge;
  let top = at ? at.y : r ? r.bottom + gap : view.top + edge;
  // Past the right or the bottom: to the other side of the point.
  if (left + w > view.left + view.width - edge) left = (at ? at.x : r ? r.right : left) - w;
  if (top + h > view.top + view.height - edge) top = (at ? at.y : r ? r.top - gap : top) - h;
  menu.style.left = Math.max(view.left + edge, Math.min(left, view.left + view.width - w - edge)) + 'px';
  menu.style.top = Math.max(view.top + edge, Math.min(top, view.top + view.height - h - edge)) + 'px';
}
// `rebuild`: the entries as they would be now; the open menu is drawn again
// from it when this member's permissions change (refreshContextMenu).
function openContextMenu(anchor, at, label, entries, { anyPage = false, rebuild = null } = {}) {
  const menu = $('context-menu');
  if ((!anyPage && (sessionLocked || !store)) || !entries.length) return;
  try { if (menu.matches(':popover-open')) menu.hidePopover(); } catch {}
  menu.setAttribute('aria-label', label);
  menu.replaceChildren(...contextMenuNodes(menu, anchor, entries));
  menu.rebuild = rebuild;
  menu.drawn = contextMenuSignature(entries);
  // A modal dialog keeps everything outside it inert (no focus, no clicks),
  // the top layer notwithstanding: the menu opens inside the top-most one.
  const modal = [...document.querySelectorAll('dialog:modal')].at(-1);
  const host = modal || document.body;
  if (menu.parentElement !== host) host.append(menu);
  surfaceOpened(menu, anchor);
  showFrom(menu, anchor);
  placeMenuAt(menu, anchor, at);
  menu.at = at;
  menu.querySelector('button, input')?.focus();
}
// A node's words count (a menu foot's reason); a slider's do not (its value moves).
const contextMenuSignature = (entries) => JSON.stringify(entries.map((it) => (it === 'sep' ? '-' : it instanceof Node ? (it.dataset?.key ? '#' + it.dataset.key + ':' + it.textContent : '#') : [it.key, it.label, it.disabled || ''])));
// An open menu with a `rebuild` follows this member's permissions: drawn
// again only when its items changed (a node in it, the volume slider, is
// made anew), focus kept on the same item.
function refreshContextMenu() {
  const menu = $('context-menu');
  if (!menu.rebuild || !menu.matches(':popover-open')) return;
  const entries = menu.rebuild();
  if (!entries.length) { menu.hidePopover(); return; }
  const sig = contextMenuSignature(entries);
  if (sig === menu.drawn) return;
  const key = document.activeElement?.closest('#context-menu [data-key]')?.dataset.key;
  const opener = surfaceOpener(menu);
  menu.replaceChildren(...contextMenuNodes(menu, opener, entries));
  menu.drawn = sig;
  placeMenuAt(menu, opener, menu.at);
  if (key) (menu.querySelector('[data-key="' + CSS.escape(key) + '"]') || menu.querySelector('button, input'))?.focus({ preventScroll: true });
}
function contextMenuNodes(menu, anchor, entries) {
  return entries.map((it) => {
    if (it === 'sep') return Object.assign(element('div', '', 'menu-sep'), { role: 'separator' });
    if (it instanceof Node) return it;
    const b = element('button', '', 'menu-item' + (it.danger ? ' danger' : ''));
    b.type = 'button';
    b.setAttribute('role', 'menuitem');
    if (it.key) b.dataset.key = it.key;
    if (it.popup) b.setAttribute('aria-haspopup', it.popup);
    b.append(svgUse(it.symbol || 'more', 's'), element('span', it.label));
    if (it.popup === 'menu') b.append(svgUse('right', 'xs menu-next'));
    if (it.hint) b.append(element('small', it.hint, 'menu-meta shortcut-hint'));
    // Not available to this member (rc.4): shown, with the reason, inert.
    if (it.disabled) {
      b.setAttribute('aria-disabled', 'true');
      b.title = it.disabled;
      b.setAttribute('aria-description', it.disabled);
      b.onclick = (e) => { e.preventDefault(); status(it.disabled); };
      return b;
    }
    if (it.key === 'invite-voice') {
      b.onclick = async () => {
        if (b.hasAttribute('aria-busy') || b.hasAttribute('aria-disabled')) return;
        b.setAttribute('aria-busy', 'true');
        const ok = await it.run();
        b.removeAttribute('aria-busy');
        if (ok && b.isConnected) {
          b.querySelector('span').textContent = 'Sent';
          b.setAttribute('aria-disabled', 'true');
        }
      };
      return b;
    }
    b.onclick = () => {
      const opener = surfaceOpener(menu);
      menu.hidePopover();
      handingOff = opener;
      try { it.run(opener ?? anchor); } finally { handingOff = null; }
    };
    return b;
  });
}
$('context-menu').addEventListener('beforetoggle', (e) => {
  if (e.newState === 'closed') queueMicrotask(() => { const m = $('context-menu'); if (!m.matches(':popover-open')) { m.replaceChildren(); m.rebuild = null; } });
});
$('context-menu').addEventListener('toggle', (e) => {
  if (e.newState === 'closed') queueMicrotask(() => { const m = $('context-menu'); if (!m.matches(':popover-open') && m.parentElement !== document.body) document.body.append(m); });
});
$('context-menu').addEventListener('contextmenu', (e) => e.preventDefault());
// App menus where the browser's menu offered nothing useful (W7): the rail,
// the channel list's background, the channel header and the statusline.
const clickable = (id) => { const b = $(id); return b && !b.hidden && b.getAttribute('aria-disabled') !== 'true' ? b : null; };
const press = (id) => () => clickable(id)?.click();
function chromeMenu(e) {
  const t = e.target instanceof Element ? e.target : null;
  if (!t || e.defaultPrevented || !store || sessionLocked) return null;
  const entries = [];
  if (t.closest('.server-rail')) return null;
  if (t.closest('#channel-head') && !t.closest('button, a, input')) {
    if (channel && readStates.has(channel.channel_id)) {
      openNotifyMenu(channel, $('channel-name'), e);
      return [];
    }
    return null;
  }
  if (t.closest('#statusline')) {
    if (detailsOpen()) entries.push({ symbol: 'link', label: 'Connection details', key: 'connection', popup: 'dialog', run: press('sl-call') });
    entries.push({ symbol: 'search', label: 'Command palette', key: 'palette', popup: 'dialog', run: press('sl-palette') });
    if (!$('sl-shortcuts').hidden) entries.push({ symbol: 'keys', label: 'Keyboard shortcuts', key: 'shortcuts', popup: 'dialog', run: press('sl-shortcuts') });
    if (settings?.pageVisible('developer')) entries.push({ symbol: 'gear', label: 'Statusline settings', key: 'appearance', popup: 'dialog', run: () => {
      settings.open('developer');
      settings.goTo('developer', 'statusline-on');
    } });
    return ['Statusline', entries];
  }
  // Your own strip is a person, the call panel its room: their menus, not
  // the channel list's.
  const strip = t.closest('#me-strip, #voice-dock');
  if (strip) {
    if (t.closest('button, a, input') && !t.closest('#my-avatar')) return null;
    const room = strip.id === 'voice-dock' && settings?.channels?.find((c) => c.channel_id === media?.call?.channel);
    if (room) openNotifyMenu(room, strip, e);
    else if (strip.id === 'me-strip' && settings?.me) openMemberMenu(settings.me.member_id, strip, e);
    return [];
  }
  if (t.closest('#navigation') && !t.closest('button, a, input, .live-room, .room-member')) {
    if (clickable('side-invite')) entries.push({ symbol: 'adduser', label: 'Invite people', key: 'invite', popup: 'dialog', run: press('side-invite') });
    if (mgmt?.can('manage_channels')) {
      entries.push({ symbol: 'plus', label: 'Create channel', key: 'create-channel', popup: 'dialog', run: (from) => mgmt.createChannel({ opener: from }) });
      entries.push({ symbol: 'plus', label: 'Create section', key: 'create-section', popup: 'dialog', run: (from) => mgmt.createSection(from) });
    }
    if (clickable('unsent-open')) entries.push({ symbol: 'alert', label: 'Unsent messages', key: 'unsent', popup: 'dialog', run: press('unsent-open') });
    return ['Channels', entries];
  }
  return null;
}
// Every other right-click (owner feedback rc.4) opens one of the app's
// menus or none: the browser's own (Back, Reload, Inspect in the Windows
// app; its page menu on the web) never shows. A text field has the system's
// menu, with spelling (W199); an older Windows app would show the page menu
// there, so it gets Cut, Copy, Paste and Select all from us. Selected text
// has Copy; a link Open link and Copy link; an image Download and Copy image
// (where the clipboard takes images). Anything else shows nothing. Touch
// keeps the system's own text handling in a selection.
const ownTextMenu = () => !!window.__noiseDesktop && !isMacApp() && !window.__noiseDesktop.systemTextMenu;
const TEXT_FIELD = 'textarea, input:is(:not([type]), [type="text"], [type="search"], [type="url"], [type="email"], [type="tel"], [type="password"], [type="number"]), [contenteditable]:not([contenteditable="false"])';
function fieldRange(field) {
  try { return field.selectionStart == null ? null : [field.selectionStart, field.selectionEnd]; } catch { return null; }
}
function editMenu(field) {
  const plain = field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement;
  const range = plain ? fieldRange(field) : null;
  const picked = plain ? (range ? field.value.slice(range[0], range[1]) : '') : String(getSelection() || '');
  const locked = plain ? field.readOnly || field.disabled : false;
  const secret = field.type === 'password';
  // Focus and the selection back in the field before the action.
  const back = () => {
    field.focus({ preventScroll: true });
    if (range) try { field.setSelectionRange(range[0], range[1]); } catch {}
  };
  // Typed in as the keyboard would (the field's undo and input events).
  const insert = (text) => {
    back();
    if (document.execCommand(text ? 'insertText' : 'delete', false, text)) return;
    if (!plain) return;
    const [a, b] = fieldRange(field) ?? [field.value.length, field.value.length];
    field.setRangeText(text, a, b, 'end');
    field.dispatchEvent(new Event('input', { bubbles: true }));
  };
  const writeClip = async (text) => { try { await navigator.clipboard.writeText(text); return true; } catch { return false; } };
  const entries = [];
  if (picked && !locked && !secret) entries.push({ symbol: 'scissors', label: 'Cut', hint: keyLabel('Mod+X'), key: 'cut', run: async () => {
    if (await writeClip(picked)) insert('');
    else { back(); if (!document.execCommand('cut')) status('Cut was blocked by the browser.'); }
  } });
  if (picked && !secret) entries.push({ symbol: 'copy', label: 'Copy', hint: keyLabel('Mod+C'), key: 'copy', run: async () => {
    back();
    if (!(await writeClip(picked)) && !document.execCommand('copy')) status('Copy was blocked by the browser.');
  } });
  if (!locked) entries.push({ symbol: 'clipboard', label: 'Paste', hint: keyLabel('Mod+V'), key: 'paste', run: async () => {
    if (field === $('message')) {
      const current = store, id = channel?.channel_id, value = field.value;
      let paste;
      try { paste = await readChatClipboard(navigator.clipboard); } catch {}
      if (current !== store || id !== channel?.channel_id || field.disabled || sessionLocked || field.value !== value) return;
      if (paste?.text) { insert(paste.text); return; }
      back();
      if (paste?.files) addFiles(paste.files);
      else status('Can’t read this clipboard item here. Try ' + keyLabel('Mod+V') + ' or attach the file.');
      return;
    }
    let text = null;
    try { text = await navigator.clipboard.readText(); } catch {}
    if (text == null) { back(); status('Paste with ' + keyLabel('Mod+V') + ': this browser keeps the clipboard from the page.'); return; }
    // Nothing to paste (empty, or not text): the selection stays.
    if (!text) { back(); status('Nothing to paste.'); return; }
    insert(text);
  } });
  if (plain ? field.value : field.textContent) entries.push({ symbol: 'selectall', label: 'Select all', hint: keyLabel('Mod+A'), key: 'select-all', run: () => {
    field.focus({ preventScroll: true });
    if (plain) field.select();
    else getSelection().selectAllChildren(field);
  } });
  return entries;
}
// An image anywhere: open it full size where it opens so, download it,
// copy it (else its address).
function pictureMenu(img) {
  const src = img.currentSrc || img.src;
  const entries = [];
  if (!src) return entries;
  if (img.classList.contains('is-zoomable')) entries.push({ symbol: 'max', label: 'Open', key: 'open', popup: 'dialog', run: () => img.click() });
  entries.push({ symbol: 'download', label: 'Download', key: 'download', run: () => downloadPicture(src, img.alt || 'image') });
  entries.push(copyImageEntry(src, img));
  if (/^https?:/.test(src) && new URL(src).origin !== location.origin) entries.push({ symbol: 'copy', label: 'Copy image link', key: 'link', run: () => copyText(src) });
  return entries;
}
// Same-origin, blob: and data: pictures download through the anchor. Another
// origin's would make the browser navigate the app away (it ignores
// `download` there): fetched into a blob where CORS allows, else opened in a
// new tab (the Windows app hands that to the system browser).
async function downloadPicture(src, name) {
  const save = (href, revoke) => {
    Object.assign(document.createElement('a'), { href, download: name, rel: 'noopener' }).click();
    if (revoke) setTimeout(() => URL.revokeObjectURL(href), 10000);
  };
  let local = false;
  try { local = /^(blob|data):/.test(src) || new URL(src, location.href).origin === location.origin; } catch {}
  if (local) { save(src); return; }
  try {
    const res = await fetch(src, { mode: 'cors', credentials: 'omit' });
    if (!res.ok) throw Error('status ' + res.status);
    save(URL.createObjectURL(await res.blob()), true);
  } catch {
    window.open(src, '_blank', 'noopener,noreferrer');
  }
}
// Copy image: the picture itself. Where it can't be copied the status says
// so (its link has an entry of its own); nothing else lands on the
// clipboard in its place.
function copyImageEntry(src, img = null) {
  return { symbol: 'image', label: 'Copy image', key: 'copy-image', run: async () => {
    if (await copyImage(src, img)) copied(null, 'Image copied.');
    else status(canCopyImages() ? COPY_IMAGE_FAILED : 'This browser can’t copy pictures.');
  } };
}
function linkMenu(a) {
  const href = a.href;
  return [
    { symbol: 'link', label: 'Open link', key: 'open-link', run: () => a.click() },
    { symbol: 'copy', label: 'Copy link', key: 'copy-link', run: () => copyText(href) },
  ];
}
// The menu for a right-click no surface handled itself: [label, entries],
// or null for none.
function fallbackMenu(e, t) {
  const touch = e.pointerType === 'touch';
  const field = t.closest(TEXT_FIELD);
  if (field) return touch || !ownTextMenu() ? 'native' : ['Edit', editMenu(field)];
  const sel = getSelection();
  const picked = sel && !sel.isCollapsed ? String(sel).trim() : '';
  if (picked && sel.containsNode(t, true)) return touch ? 'native' : ['Selection', [{ symbol: 'copy', label: 'Copy', hint: keyLabel('Mod+C'), key: 'copy', run: () => copyText(String(sel)) }]];
  if (t.closest('#lightbox-stage') && lightboxShare) {
    const dl = $('lightbox-download');
    const entries = [];
    if (dl && !dl.hidden) entries.push({ symbol: lightboxShare.external ? 'link' : 'download', label: dl.getAttribute('aria-label') || 'Download', key: 'download', run: () => dl.click() });
    entries.push(copyImageEntry(lightboxShare.src, $('lightbox-img')));
    if (lightboxShare.external) entries.push({ symbol: 'copy', label: 'Copy image link', key: 'link', run: () => copyText(lightboxShare.src) });
    if (canOpenShareSheet()) entries.push({ symbol: 'export', label: 'Share', key: 'share', run: () => shareLightbox() });
    return [lightboxShare.name || 'Image', entries];
  }
  const a = t.closest('a[href]');
  if (a && !a.getAttribute('href').startsWith('javascript:')) return ['Link', linkMenu(a)];
  const img = t.closest('img');
  if (img) return [img.alt || 'Image', pictureMenu(img)];
  return null;
}
document.addEventListener('contextmenu', (e) => {
  const menu = chromeMenu(e);
  const at = e.clientX || e.clientY ? { x: e.clientX, y: e.clientY } : null;
  if (menu) {
    e.preventDefault();
    const [label, entries] = menu;
    if (entries?.length) openContextMenu(e.target, at, label, entries);
    return;
  }
  const t = e.target instanceof Element ? e.target : e.target?.parentElement;
  if (e.defaultPrevented || !t) return;
  // A person on the voice stage (their card or their stream's tile).
  const person = !t.closest('button, a[href], input') && t.closest('#room-media [data-member-id]');
  if (person && store && !sessionLocked) {
    e.preventDefault();
    openMemberMenu(Number(person.dataset.memberId), person, e);
    return;
  }
  const fall = fallbackMenu(e, t);
  if (fall === 'native') return;
  e.preventDefault();
  if (!fall || !fall[1].length) return;
  // Before sign-in (no session) a field's or link's menu still opens: the
  // shared menu is the page's own, not the workspace's.
  // A field's, link's or image's menu opens before sign-in and on the lock
  // screen too: it holds nothing of the workspace.
  openContextMenu(t, at, fall[0], fall[1], { anyPage: true });
});
$('context-menu').addEventListener('keydown', (e) => {
  const menu = $('context-menu');
  if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); menu.hidePopover(); return; }
  // The volume slider keeps its own arrow keys.
  if (e.target.matches('input') || !['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
  const items = [...menu.querySelectorAll('button, input')];
  const at = items.indexOf(document.activeElement);
  const next = e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : (at + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
  items[next]?.focus();
  e.preventDefault();
});
// Links to a channel or a message (Copy link): this client's address with
// `#c=<channel>` or `#m=<channel>.<seq>[.<thread root>]`, opened by a member
// of the same host (followLink).
const clientBase = () => location.origin + location.pathname;
const channelLink = (id) => clientBase() + '#c=' + id;
const messageLink = (c, m) => clientBase() + '#m=' + c + '.' + m.seq + (isThreadReply(m) ? '.' + m.thread_root_seq : '');
const cidChannel = (cid) => Number(String(cid).split(':')[0]);
function mentionInComposer(name) {
  const input = $('message');
  if (!input || input.disabled) return;
  const start = input.selectionStart ?? input.value.length, end = input.selectionEnd ?? input.value.length;
  const before = input.value.slice(0, start);
  input.focus();
  input.setRangeText((before && !/\s$/.test(before) ? ' ' : '') + '@' + name + ' ', start, end, 'end');
  input.dispatchEvent(new Event('input', { bubbles: true }));
}
// Marks the channel read to its newest message (as reading it does).
function markChannelRead(c) {
  const s = stateOf(c.channel_id);
  if (!s || !store || !channelHasUnread(c) || s.latest_seq <= (readMarker(c.channel_id) ?? 0)) return;
  pendingRead.set(c.channel_id, s.latest_seq);
  paintUnread();
  publishUnread();
  sendMarks(store, c.channel_id);
  redrawNotifyMenu();
}
const channelHasUnread = (c) => { const s = stateOf(c.channel_id); return !!s && (s.unread > 0 || s.mentions > 0); };
// A person (a member row, a voice room's occupant, a message's author).
function openMemberMenu(memberId, anchor, e) {
  const name = memberMenuName(memberId);
  if (!store || !settings || !name) return;
  openContextMenu(anchor, pointAt(e), name, memberMenuEntries(memberId, anchor), { rebuild: () => memberMenuEntries(memberId, anchor) });
}
function memberMenuName(memberId) {
  const profile = profiles.get(memberId) || lastOnlineMembers.find((m) => m.member_id === memberId);
  return profile?.display_name || members.get(memberId);
}
function memberMenuEntries(memberId, anchor) {
  const name = memberMenuName(memberId);
  if (!store || !settings || !name) return [];
  const self = memberId === settings.me?.member_id;
  const voiceInfo = media?.memberVoiceInfo(memberId);
  const contact = [{ symbol: 'user', label: 'Profile', key: 'profile', popup: 'dialog', run: (from) => openMemberCard(memberId, from?.isConnected ? from : anchor, null) }];
  if (!self) contact.unshift({ symbol: 'chat', label: 'Message', key: 'message', run: () => openDirectMessage(memberId) });
  const entries = [];
  if (!$('message').disabled) contact.push({ symbol: 'at', label: 'Mention', key: 'mention', run: () => mentionInComposer(name) });
  // In your call: their volume, for you.
  if (!self && media?.call?.connected && !voiceInfo?.isStreamOnly && voiceInfo?.channelId === media.call.channel) {
    const row = element('div', '', 'menu-volume');
    const text = element('span', '', 'menu-volume-label tabular');
    const slider = document.createElement('input');
    Object.assign(slider, { type: 'range', min: '0', max: '200', step: '5', className: 'studio-range member-vol-slider' });
    slider.setAttribute('aria-label', 'Volume for ' + name);
    const show = (pct) => { slider.value = String(pct); syncRangeFill(slider); text.textContent = pct === 0 ? 'Volume · Muted' : 'Volume · ' + pct + '%'; };
    show(media.getUserVolume(memberId));
    slider.oninput = () => {
      const pct = Number(slider.value);
      media.setUserVolume(memberId, pct);
      show(pct);
    };
    row.append(text, slider);
    const muted = media.getUserVolume(memberId) === 0;
    entries.push(row, { symbol: muted ? 'vol' : 'volx', label: muted ? 'Unmute for me' : 'Mute for me', key: 'mute', run: () => {
      media.toggleUserMute(memberId);
    } });
  }
  const track = !self && voiceInfo?.isStreaming ? liveTrack(voiceInfo.channelId, memberId) : null;
  if (track) entries.push({ symbol: 'monitor', label: 'Watch stream', key: 'watch', run: () => watchStream(voiceInfo.channelId, memberId, track) });
  // Invite to your voice channel, and what this member's permissions allow
  // doing to them (rc.4): server mute, move, disconnect, roles, kick, ban.
  const managing = mgmt ? mgmt.memberEntries(memberId, anchor) : [];
  if (entries.length) entries.push('sep');
  entries.push(...contact);
  const invite = managing.find(it => it.key === 'invite-voice');
  if (invite) entries.push(invite);
  const moderation = () => {
    const list = mgmt?.memberEntries(memberId, anchor) || [];
    return list[0]?.key === 'invite-voice' ? list.slice(2) : list;
  };
  if (moderation().length) entries.push('sep', {
    symbol: 'shield', label: 'Moderate', key: 'moderate', popup: 'menu',
    run: from => openContextMenu(from ?? anchor, null, 'Moderate ' + name, moderation(), { rebuild: moderation }),
  });
  else if (!self && !mgmt && settings.pageVisible('members')) entries.push('sep', { symbol: 'shield', label: 'Manage member…', key: 'manage', popup: 'dialog', run: () => settings.open('members') });
  return entries;
}
// An image in a message: an attachment (this device's copy) or an embed.
function openImageMenu(img, e) {
  const row = img.closest('.post');
  const media = img.media || {};
  const external = img.classList.contains('inline-media-preview');
  const src = media.src || img.currentSrc || img.src;
  const name = media.name || img.alt || 'Image';
  const entries = [];
  if (img.classList.contains('is-zoomable')) entries.push({ symbol: 'max', label: 'Open', key: 'open', popup: 'dialog', run: () => img.click() });
  if (external) entries.push({ symbol: 'link', label: 'Open original', key: 'original', run: () => window.open(src, '_blank', 'noopener,noreferrer') });
  else if (media.downloadUrl) entries.push({ symbol: 'download', label: 'Download', key: 'save', run: () => Object.assign(document.createElement('a'), { href: media.downloadUrl, download: name }).click() });
  const msg = currentMessage(row?.dataset.cid);
  const link = external ? src : msg ? messageLink(cidChannel(row.dataset.cid), msg) : null;
  entries.push(copyImageEntry(src, img));
  if (link) entries.push({ symbol: 'copy', label: external ? 'Copy image link' : 'Copy message link', key: 'link', run: () => copyText(link) });
  const fav = img.closest('.inline-media-wrap')?.querySelector('.gif-fav-btn:not(:disabled)');
  if (fav) entries.push({ symbol: 'smile', label: 'Save GIF', key: 'gif', run: () => fav.click() });
  openContextMenu(img, pointAt(e), name, entries);
}
// The feed's and the thread pane's own: a message (its More menu at the
// pointer) or an image. A person's name and avatar have theirs
// (inspectable).
function feedContextMenu(e) {
  const t = e.target;
  if (e.defaultPrevented || !(t instanceof Element)) return;
  if (t.closest('textarea, input, select, [contenteditable]:not([contenteditable="false"])')) return;
  const sel = getSelection();
  if (sel && !sel.isCollapsed && sel.toString().trim() && sel.containsNode(t, true)) return;
  const img = t.closest('img.post-image, img.inline-media-preview');
  if (img) { e.preventDefault(); openImageMenu(img, e); return; }
  if (t.closest('a[href]')) return;
  const row = t.closest('.post');
  if (!row) return;
  e.preventDefault();
  if (row.dataset.cid && currentMessage(row.dataset.cid)) openMessageMenu(row.dataset.cid, row, pointAt(e));
}
// A long press on touch is a right-click: held still for half a second,
// the menu opens where the finger was as it lifts (a lift would close a menu
// already open), and that tap does nothing else. The browser's own long-press
// menu stays shut while a press is held.
{
  let press = null, swallowUntil = 0;
  const cancel = () => { if (press) clearTimeout(press.timer); press = null; };
  document.addEventListener('pointerdown', (e) => {
    cancel();
    if (e.pointerType !== 'touch' || !(e.target instanceof Element) || e.target.closest('textarea, input, select, [contenteditable]:not([contenteditable="false"]), [popover], dialog')) return;
    const p = { target: e.target, x: e.clientX, y: e.clientY, long: false };
    p.timer = setTimeout(() => { p.long = true; }, 500);
    press = p;
  }, true);
  // A finger that moves on, also after the hold (a member dragged to another
  // room, rc.8), was not a long press.
  document.addEventListener('pointermove', (e) => { if (press && Math.hypot(e.clientX - press.x, e.clientY - press.y) > 10) cancel(); }, true);
  // Opened once the tap's own events (its click, which would close it
  // again) have passed, or soon after the lift when none come.
  let lifted = null;
  const openLifted = () => {
    const p = lifted;
    lifted = null;
    if (p?.target.isConnected) p.target.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: p.x, clientY: p.y }));
  };
  const lift = () => {
    const p = press;
    cancel();
    if (!p?.long) return;
    swallowUntil = Date.now() + 800;
    lifted = p;
    setTimeout(openLifted, 350);
  };
  document.addEventListener('pointerup', lift, true);
  document.addEventListener('pointercancel', lift, true);
  document.addEventListener('scroll', () => { if (press && !press.long) cancel(); }, true);
  document.addEventListener('click', (e) => {
    if (Date.now() >= swallowUntil) return;
    swallowUntil = 0;
    e.preventDefault();
    e.stopImmediatePropagation();
    if (lifted) setTimeout(openLifted);
  }, true);
  document.addEventListener('contextmenu', (e) => {
    if (!e.isTrusted || !(press || Date.now() < swallowUntil)) return;
    if (press) press.long = true;
    e.preventDefault();
    e.stopImmediatePropagation();
  }, true);
}
// A channel or message link opened here (`#c=` / `#m=`), followed once the
// channel list has arrived (refresh).
let pendingLink = null;
// A #dms address (another server's inbox row) waits for the first refresh.
let pendingInbox = false;
function parseClientLink(hash) {
  const c = /^#c=(\d+)$/.exec(hash);
  if (c) return { channel: Number(c[1]) };
  const m = /^#m=(\d+)\.(\d+)(?:\.(\d+))?$/.exec(hash);
  return m ? { channel: Number(m[1]), seq: Number(m[2]), root: m[3] == null ? null : Number(m[3]) } : null;
}
async function followLink(fresh = false) {
  const link = pendingLink;
  if (!link || !store || sessionLocked || !readNotifyReady || !settings?.channels) return;
  const target = settings.channels.find((x) => x.channel_id === link.channel && x.accessible) || dmList.find((d) => d.channel_id === link.channel);
  // A notification can beat the first channel list for a new DM.
  if (!target && !fresh && !store.offlineView) { requestRefresh(); return; }
  pendingLink = null;
  if (!target) { status('That link is to a channel you can’t open.'); return; }
  if (link.seq == null) {
    if ($('settings-editor').open) $('settings-editor').close();
    selectChannel(target);
    setDrawer();
    return;
  }
  const got = await showInFeed(link.channel, link.root ?? link.seq);
  if (got === 'shown' && link.root != null) openThread(link.root, null, { at: link.seq });
  else if (got === 'gone' || got === 'missing') status('That message is no longer here.');
}

// A message or channel link to this server opens in place (D05). With Ctrl,
// Cmd, Shift or the middle button it is the browser's, as any link.
document.addEventListener('click', (e) => {
  if (e.defaultPrevented || e.button || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey || !store || sessionLocked) return;
  const a = e.target.closest?.('a[href]');
  if (!a || a.origin !== location.origin || a.pathname !== location.pathname || a.search) return;
  const link = parseClientLink(a.hash);
  if (!link) return;
  e.preventDefault();
  pendingLink = link;
  followLink();
});

// OS notifications (work package 4 provides the hook; the opt-in belongs to
// Settings, work package 10). A channel's count going up while the page is
// not being read fires a cancelable noise:notify { channel_id, name, dm,
// kind: 'mention' | 'message' }, within the channel's level and never while
// muted. Unhandled, with the opt-in on and the browser's permission given,
// a Notification names the channel and nothing of the message.
const NOTIFY_KEY = 'noise.notify.desktop.v1';
let closeOffer = null, macOffered = false, sharingMacScreen = false, macNotificationsOn = false;
if (isMacApp()) {
  window.addEventListener('noise-mac', ({ detail }) => {
    if (detail?.type === 'notification' && !sessionLocked) openNotified(detail.channelId);
    if (detail?.type === 'notifications') {
      macNotificationsOn = detail.enabled === true;
      $('notif-desktop').checked = macNotificationsOn;
    }
    if (detail?.type === 'voice-moved') leftVoice(detail.from);
    // The Mac keeps trying behind a page it restored without the server.
    if (detail?.type === 'retryConnection') tryOnline(false);
    if (detail?.type === 'action' && detail.action === 'settings' && !$('settings-editor').open) $('open-settings')?.click();
    if (detail?.type === 'share') sharingMacScreen = !!detail.screen && !['ended', 'cancelled', 'error'].includes(detail.state);
  });
  window.addEventListener('noise:session-cleared', () => { sharingMacScreen = false; });
}
// The offer ends with the session, or once Settings has answered it.
for (const answered of ['noise:session-cleared', 'noise:desktop-notifications'])
  window.addEventListener(answered, () => closeOffer?.());
function notificationsOn() {
  if (isMacApp()) return macNotificationsOn;
  // The phone worker owns system alerts. Keep the existing foreground cue.
  if (!window.__noiseDesktop && isMobileDevice()) return false;
  try { return localStorage.getItem(NOTIFY_KEY) === 'on'; } catch { return false; }
}
// What notifies is the arrival itself (chat.mjs arrival: a message from
// someone else, or a mention, newer than any this page has dealt with),
// never a count going up: the counts stop at the host's cap. Progress is
// its own: `notifiedThrough` (channel -> seq) moves only here, whichever
// state shows an arrival first (a chat event, or a channel list that
// painted the badge before the event came), so each arrival notifies once.
// A channel first seen in a list (the page loading, access given) starts
// at what it holds. A new conversation (a DM first seen once the page is
// ready, from its event or from a list) starts at nothing, so what is
// unread in it notifies; one an event brings before any list names it
// waits, pending, until one does. A channel whose state this page dropped
// (a lapsed lease, access taken) keeps how far it had notified
// (`notifiedBefore`, for this profile's page): when the state comes back
// (the lease renewed, access given again) nothing at or below that seq
// notifies again, a DM included.
const notifiedThrough = new Map();
const notifiedBefore = new Map();
const notifiedBaseline = new Map();
const arrivalsUnlisted = new Set();
let listedDms = new Set();
function noteArrivals(s, fromEvent = false) {
  const id = s?.channel_id;
  if (id == null || !readStates.has(id)) return;
  let through = notifiedThrough.get(id);
  if (through == null) {
    const before = notifiedBefore.get(id) ?? 0;
    notifiedBefore.delete(id);
    if (!readNotifyReady || !(fromEvent || listedDms.has(id))) {
      notifiedThrough.set(id, Math.max(before, arrival(null, s).notified));
      notifiedBaseline.set(id, s);
      return;
    }
    through = before;
    notifiedThrough.set(id, through);
  }
  const c = [...(settings?.channels || []), ...dmList].find((x) => x.channel_id === id);
  if (!c) { arrivalsUnlisted.add(id); return; }
  arrivalsUnlisted.delete(id);
  // As shown now: this device's reads applied, a mute that ran out ended;
  // its level and mute decide (chat.mjs arrival).
  const { kind, notified } = arrival(notifiedBaseline.get(id) ?? null, stateOf(id), through);
  notifiedThrough.set(id, notified);
  notifiedBaseline.set(id, s);
  if (kind && readNotifyReady) notifyArrival(c, kind);
}
let lastMessageCue = -Infinity, lastWasMention = false;
// Everyone watching a whole shared display would read a notification naming
// a person (C08). The apps know their own shares; this is the browser's.
const sharingWholeScreen = () => sharingMacScreen ||
  share?.active?.stream?.getVideoTracks?.()[0]?.getSettings?.().displaySurface === 'monitor';
function notifyArrival(c, kind) {
  if (sessionLocked || !readStates.has(c.channel_id)) return;
  const mention = kind === 'mention';
  if (c.channel_id === channel?.channel_id && feedReadable()) return;
  const detail = { channel_id: c.channel_id, name: c.name, dm: !!c.isDm, kind: mention ? 'mention' : 'message' };
  // No OS notification while the window is in front.
  const focused = document.hasFocus() && !document.hidden;
  if (!window.dispatchEvent(new CustomEvent('noise:notify', { cancelable: true, detail }))) return;
  // One short cue for a batch. Let the OS handle background notification
  // audio when enabled so a single message does not ring twice.
  const on = notificationsOn();
  if (!remoteVoice && (focused || (media?.call?.connected && !on) || (isMacApp() && on)) && !store?.offlineView) {
    if (performance.now() - lastMessageCue > 800 || (mention && !lastWasMention)) {
      lastMessageCue = performance.now();
      lastWasMention = mention;
      if (settings?.alerts && isMobileDevice()) {
        const state = stateOf(c.channel_id);
        const seq = mention ? Math.max(state?.last_mention_seq ?? 0, state?.last_thread_mention_seq ?? 0) : state?.last_other_seq;
        settings.alerts.messageCue(c.channel_id, seq, () => interactionCue(detail.kind));
      } else interactionCue(detail.kind);
    }
  }
  if (focused || !on || (c.isDm && sharingWholeScreen())) return;
  const where = c.isDm ? 'from ' + c.name : 'in #' + c.name;
  systemNotification((mention ? 'You were mentioned ' : 'New message ') + where, c.channel_id, 'noise:' + c.channel_id, { kind: c.isDm ? 'dm' : 'other' });
}
// A system notification naming `channelId`, whose click shows it. Noise for
// Windows shows its own, branded notification (rc.3 F-10), from this page
// whether or not it is the server shown; a browser uses its permission.
function systemNotification(body, channelId, tag, { silent = false, kind = 'other' } = {}) {
  if (isMacApp()) {
    // macOS enforces the app-wide opt-in and whole-screen guard across
    // servers. Noise's own cues honor the sound and volume preferences.
    window.noiseMac.request('notify', { title: serverProfile.name || 'Noise', body, channelId, silent: true, kind }).catch(() => {});
    return;
  }
  const desktop = window.__noiseDesktop;
  if (desktop?.notify) {
    desktop.notify({ title: serverProfile.name || 'Noise', body, channelId, silent, kind });
    return;
  }
  if (typeof Notification !== 'function' || Notification.permission !== 'granted') return;
  try {
    const note = new Notification(serverProfile.name || 'Noise', { body, tag, silent });
    note.onclick = () => { window.focus(); openNotified(channelId); note.close(); };
  } catch {}
}
function openNotified(id) {
  const c = [...(settings?.channels || []), ...dmList].find((x) => x.channel_id === id);
  if (c && knownChannel(id)) { selectChannel(c); setDrawer(); }
}
// A voice invite to this member: its card rings (the invite cue),
// and with the opt-in on and Noise in the background a system notification
// names who and which room; its click opens the room. The inviter's DM
// decides as a DM would: muted or set to Nothing, the invite card still
// shows but neither rings nor notifies. Another device in voice takes it.
function notifyVoiceInvite(invite) {
  if (sessionLocked || remoteVoice || !invite || media?.call?.channel === invite.channel_id) return;
  const dm = dmList.find((d) => d.peer_id === invite.inviter_id);
  const view = dm && readStates.has(dm.channel_id) ? unreadView(stateOf(dm.channel_id)) : null;
  if (view && (view.muted || view.level === 'nothing')) return;
  const detail = { channel_id: invite.channel_id, name: invite.room, dm: false, kind: 'invite', from: invite.who };
  if (!window.dispatchEvent(new CustomEvent('noise:notify', { cancelable: true, detail }))) return;
  const played = interactionCue('invite');
  const focused = document.hasFocus() && !document.hidden;
  const on = notificationsOn();
  if (focused || !on || store?.offlineView || sharingWholeScreen()) return;
  if (isMacApp()) return systemNotification(invite.who + ' invites you to ' + invite.room, invite.channel_id, '', { kind: 'invite' });
  systemNotification(invite.who + ' invites you to ' + invite.room, invite.channel_id, 'noise:invite:' + invite.invite_id, { silent: played, kind: 'invite' });
}
// Its click shows Noise on that conversation.
window.addEventListener('noise-desktop-notification', (e) => openNotified(e.detail?.channelId));
// The desktop apps ask once, after a conversation, whether to show
// notifications (rc.3 F-10). They stay off until chosen: a notification
// names the conversation (and a DM's sender) on screen, so it is opt-in.
// Settings › Notifications changes it later.
function offerDesktopNotifications() {
  if (isMacApp()) {
    if (macOffered || !store || store.offlineView || sessionLocked) return;
    macOffered = true;
    const current = store;
    window.noiseMac.request('notificationState', { offer: true }).then(state => {
      if (current !== store || sessionLocked || media?.call || media?.prompt || media?.pendingMove) return;
      macNotificationsOn = state.enabled === true;
      if (state.offered !== false || state.enabled) return;
      const { box, later, close } = askNotifications('mac-notify', 'Show Mac notifications?', 'Get mentions, direct messages and voice invites in the background. DMs show the sender and server only.', async button => {
        later.disabled = button.disabled = true;
        try {
          await setMacNotifications(true);
          close();
        } catch (error) {
          box.querySelector('small').textContent = error.message || 'Check System Settings › Notifications, then try again.';
          later.disabled = button.disabled = false;
        }
      });
    }).catch(() => { macOffered = false; });
    return;
  }
  if (!window.__noiseDesktop?.notify) return;
  try {
    if (localStorage.getItem(NOTIFY_KEY) != null) return;
    localStorage.setItem(NOTIFY_KEY, 'off');
  } catch { return; }
  const { close } = askNotifications('notify', 'Show Windows notifications?', 'Get mentions, direct messages and voice invites in the background. You can change this in Settings.', () => {
    close();
    window.dispatchEvent(new CustomEvent('noise:desktop-notifications', { detail: { on: true } }));
  });
}
// W174: the same offer in both apps. It waits for Enable or Not now.
function askNotifications(kind, title, detail, enable) {
  const previous = document.activeElement;
  const box = toast(kind, title, detail, 'Enable', enable, { persistent: true });
  box.setAttribute('role', 'status');
  box.querySelector('svg')?.replaceWith(icon('bell'));
  const accept = box.querySelector('button');
  accept.className = 'btn-accent';
  const later = document.createElement('button');
  later.type = 'button';
  later.textContent = 'Not now';
  const close = () => {
    const focused = box.contains(document.activeElement);
    box.remove();
    if (focused && previous?.isConnected && previous.checkVisibility()) previous.focus({ preventScroll: true });
    if (closeOffer === close) closeOffer = null;
  };
  closeOffer = close;
  later.onclick = close;
  accept.before(later);
  return { box, accept, later, close };
}
// A message in a conversation this page did not list yet (a new DM): its
// state came with the event, its name with this channel list. It notifies
// now (noteArrivals).
function notifyListedArrivals() {
  for (const id of [...arrivalsUnlisted]) if (knownChannel(id)) noteArrivals(readStates.get(id), true);
}
// The opt-in, for the Settings screen: { on } turns desktop notifications on
// (asking the browser's permission, so send it from a click) or off.
window.addEventListener('noise:desktop-notifications', (e) => {
  const on = !!e.detail?.on;
  if (isMacApp()) { macNotificationsOn = on; return; }
  try { localStorage.setItem(NOTIFY_KEY, on ? 'on' : 'off'); } catch {}
  if (on && typeof Notification === 'function' && Notification.permission === 'default') Notification.requestPermission().catch(() => {});
});
// ------------------------------------------------ direct messages inbox
// Option A: the rail's Noise mark swaps the channel list for this server's
// conversations. The chat on screen, the call panel and the me strip stay;
// on a phone the inbox is the channel drawer. Opening a DM anywhere (a
// notification, the palette, a profile's Message) shows the inbox; opening
// a channel, or this server's rail tile, goes back to the channels.
// Other servers are listed by name only: their conversations stay on their
// own origin (window.NoiseShell.otherServers, openServerInbox).
const sidebarRows = (selector = 'button[data-id]') => [...$('channels').querySelectorAll(selector), ...$('inbox-list').querySelectorAll(selector)];
const sidebarRow = (id) => sidebarRows('button[data-id="' + id + '"]')[0] || null;
function syncInboxMode() {
  const open = inboxOpen && !!store;
  $('inbox').hidden = !open;
  $('navigation').classList.toggle('is-inbox', open);
  $('navigation').setAttribute('aria-label', open ? 'Direct messages' : 'Channels');
  if (open) { document.body.dataset.inbox = 'open'; $('rail-dms').setAttribute('aria-current', 'page'); }
  else { delete document.body.dataset.inbox; $('rail-dms').removeAttribute('aria-current'); }
  const localTile = $('server-list').querySelector('[data-local-server]');
  if (open) localTile?.removeAttribute('aria-current');
  else localTile?.setAttribute('aria-current', 'page');
  // Expanded while the inbox shows: open, and its drawer open where the
  // channel list is a drawer.
  $('rail-dms').setAttribute('aria-expanded', String(open && (!navIsDrawer() || document.body.dataset.navOpen === 'true')));
  $('nav-toggle').setAttribute('aria-label', open ? 'Show direct messages' : 'Show channels');
  $('nav-toggle').title = open ? 'Show direct messages' : 'Show channels';
}
// `focus`: move focus into the inbox (keyboard openings). `drawer`: where
// the channel list is a drawer (phone, narrow), open it (the rail's mark).
function openInbox({ focus = false, drawer = false } = {}) {
  if (!store) return;
  const was = inboxOpen;
  inboxOpen = true;
  syncInboxMode();
  renderInbox();
  if (drawer && navIsDrawer() && document.body.dataset.navOpen !== 'true') setDrawer('nav');
  else if (focus && !navIsDrawer()) inboxFocusTarget()?.focus({ preventScroll: true });
  if (!was) publishUnread();
}
// `back`: the server tile's way back, which also leaves an open DM for the
// last channel shown on this server.
function closeInbox({ back = false } = {}) {
  if (!inboxOpen) return;
  const hadFocus = $('inbox').contains(document.activeElement);
  inboxOpen = false;
  inboxQuery = $('inbox-find').value = '';
  syncInboxMode();
  renderInbox();
  if (back && channel?.isDm) {
    const known = [...(settings?.channels || [])].find((c) => c.channel_id === lastServerChannel && c.accessible);
    const fallback = known || (settings?.channels || []).find((c) => c.accessible && c.kind === 'text');
    if (fallback) selectChannel(fallback);
  }
  if (hadFocus) (sidebarRow(channel?.channel_id) || $('jump')).focus({ preventScroll: true });
}
function inboxFocusTarget() {
  const rows = [...$('inbox-list').querySelectorAll('button')].filter((b) => b.checkVisibility?.() ?? true);
  return $('inbox-list').querySelector('button[aria-current=page]') || rows[0] || $('inbox-find');
}
function startConversation(event) {
  const current = store;
  if (!current || sessionLocked) return;
  const search = element('input');
  search.type = 'search';
  search.maxLength = 64;
  search.autocomplete = 'off';
  search.placeholder = 'Search members';
  search.setAttribute('aria-label', search.placeholder);
  const list = element('div', '', 'vinvite-list');
  list.setAttribute('role', 'group');
  list.setAttribute('aria-label', 'Members');
  const summary = element('p', '', 'sr-only');
  summary.setAttribute('role', 'status');
  const touch = matchMedia('(pointer: coarse)').matches;
  const dlg = openDialog({ title: 'New message', className: 'vinvite-dialog dm-picker', body: [search, summary, list], opener: event?.currentTarget,
    actions: [{ kind: 'cancel', label: 'Cancel' }],
    focus: () => touch ? list.parentNode.querySelector('[data-action=cancel]') : search });
  const draw = () => {
    const matches = mentionMatches(mentionPeople(true), search.value.trim().replace(/^@/, ''), 50);
    list.replaceChildren(...matches.map(({id, name}) => {
      const row = element('button', '', 'vinvite-row dm-pick');
      row.type = 'button';
      row.append(settings.badge('member', profiles.get(id) || { member_id: id }, name), element('span', name));
      row.onclick = () => {
        if (store !== current || sessionLocked || !dlg.dialog.open || dlg.signal.aborted) return;
        if (members.get(id) !== name || id === settings.me.member_id) { draw(); return; }
        dlg.close();
        openDirectMessage(id);
      };
      return row;
    }));
    summary.textContent = matches.length ? 'First match, ' + matches[0].name : 'No matching members.';
    if (!matches.length) list.append(element('p', summary.textContent, 'mgmt-note'));
    list.scrollTop = 0;
  };
  search.oninput = draw;
  const choose = event => {
    event.preventDefault();
    list.querySelector('button')?.click();
  };
  search.onkeydown = event => {
    if (event.key === 'Enter' && !event.isComposing && event.keyCode !== 229) choose(event);
  };
  dlg.form.onsubmit = choose;
  draw();
}
function inboxRow(c, serverLabel) {
  const button = element('button', '', 'inbox-row dm-channel');
  button.type = 'button';
  button.dataset.id = c.channel_id;
  const text = element('span', '', 'inbox-text');
  text.append(element('span', c.name, 'channel-name'), element('span', crossDm.inboxContext(c, serverLabel), 'inbox-context'));
  button.append(settings.badge('member', profiles.get(c.peer_id) || { member_id: c.peer_id, display_name: c.name, avatar_hash: c.peer_avatar_hash }, c.name), text);
  const when = inboxAgo(c.last_activity_ms);
  if (when) {
    const stamp = element('span', when, 'inbox-when tabular');
    stamp.setAttribute('aria-hidden', 'true');
    stamp.title = dateTime(c.last_activity_ms);
    button.append(stamp);
  }
  button.append(element('span', '', 'current-mark'));
  button.dataset.ctl = 'chan:' + c.channel_id;
  button.setAttribute('aria-haspopup', 'menu');
  button.setAttribute('aria-expanded', 'false');
  if (c.channel_id === channel?.channel_id) button.setAttribute('aria-current', 'page');
  button.addEventListener('contextmenu', (e) => { e.preventDefault(); openNotifyMenu(c, button, e); });
  button.onclick = () => { selectChannel(c); setDrawer(); };
  return button;
}
function serverRow(server) {
  const button = element('button', '', 'inbox-row inbox-server');
  button.type = 'button';
  button.dataset.origin = server.origin;
  const mark = element('span', serverInitials(server.name), 'server-initials');
  mark.setAttribute('aria-hidden', 'true');
  const text = element('span', '', 'inbox-text');
  const unread = Number.isSafeInteger(server.dms) && server.dms > 0;
  text.append(element('span', server.name, 'channel-name'),
    element('span', unread ? (server.dms === 1 ? '1 unread conversation' : badgeCount(server.dms) + ' unread conversations') : 'Open its direct messages', 'inbox-context'));
  button.append(mark, text);
  if (unread) {
    const badge = element('span', badgeCount(server.dms), 'badge channel-badge tabular');
    badge.setAttribute('aria-hidden', 'true');
    button.append(badge);
    button.classList.add('has-unread');
  }
  button.title = 'Open ' + server.name;
  button.onclick = () => window.NoiseShell?.openServerInbox?.(server.origin);
  return button;
}
// Draws the inbox list; unread marks are painted in place (paintUnread).
// Unchanged, the rows stay as they are (focus and hover survive refreshes).
function renderInbox() {
  const list = $('inbox-list');
  if (!store || !settings) {
    inboxSignature = '';
    list.replaceChildren();
    return;
  }
  const here = serverName();
  const entries = inboxEntries(dmList, inboxQuery);
  const others = sessionLocked ? [] : (window.NoiseShell?.otherServers?.() || [])
    .filter((s) => !inboxQuery || s.name.toLocaleLowerCase().includes(inboxQuery.trim().toLocaleLowerCase()));
  const peers = entries.map((c) => { const p = profiles.get(c.peer_id); return [c.peer_id, p?.display_name, p?.avatar_hash]; });
  // Times move on: a list showing them is redrawn once a minute at most.
  const minute = entries.some((c) => Number.isSafeInteger(c.last_activity_ms)) ? Math.floor(Date.now() / 60_000) : 0;
  const signature = JSON.stringify([here, inboxQuery, entries, peers, others, minute, sessionLocked, crossDm.signature()]);
  if (signature === inboxSignature && list.childElementCount) { paintUnread(); return; }
  inboxSignature = signature;
  const focusedId = document.activeElement?.closest?.('#inbox-list button')?.dataset.id;
  const focusedOrigin = document.activeElement?.closest?.('#inbox-list button')?.dataset.origin;
  const groups = [];
  const recent = element('section', '', 'channel-section inbox-section');
  recent.setAttribute('aria-labelledby', 'inbox-recent');
  const heading = element('h3', 'Recent', 'sec');
  heading.id = 'inbox-recent';
  recent.append(heading);
  if (entries.length) for (const c of entries) recent.append(inboxRow(c, here));
  else if (inboxQuery.trim()) recent.append(element('p', 'No conversations match “' + inboxQuery.trim() + '”.', 'inbox-empty'));
  else {
    const empty = element('div', '', 'inbox-empty');
    const start = element('button', 'Find someone to message', 'chrome-btn');
    start.type = 'button';
    start.onclick = startConversation;
    empty.append(element('p', 'No direct messages on ' + here + ' yet.'), start);
    recent.append(empty);
  }
  groups.push(recent);
  if (others.length) {
    const section = element('section', '', 'channel-section inbox-section');
    section.setAttribute('aria-labelledby', 'inbox-others');
    const title = element('h3', 'Other servers', 'sec');
    title.id = 'inbox-others';
    section.append(title, ...others.map(serverRow));
    groups.push(section);
  }
  list.replaceChildren(...groups);
  if (focusedId) list.querySelector('button[data-id="' + focusedId + '"]')?.focus({ preventScroll: true });
  else if (focusedOrigin) [...list.querySelectorAll('button[data-origin]')].find((b) => b.dataset.origin === focusedOrigin)?.focus({ preventScroll: true });
  paintUnread();
}
$('rail-dms').onclick = () => {
  if (!store) return;
  if (inboxOpen) {
    if (navIsDrawer() && document.body.dataset.navOpen !== 'true') { setDrawer('nav'); return; }
    closeInbox();
    return;
  }
  openInbox({ drawer: true });
};
$('inbox-close').onclick = () => setDrawer();
$('inbox-new').onclick = startConversation;
$('inbox-find').addEventListener('input', () => { inboxQuery = $('inbox-find').value; renderInbox(); });
$('inbox-find').addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && $('inbox-find').value) { e.preventDefault(); e.stopPropagation(); $('inbox-find').value = inboxQuery = ''; renderInbox(); return; }
  if (e.key === 'ArrowDown' || (e.key === 'Enter' && inboxQuery.trim())) {
    const first = $('inbox-list').querySelector('button');
    if (!first) return;
    e.preventDefault();
    if (e.key === 'Enter') first.click(); else first.focus();
  }
});
// Up and down through the inbox rows, as a list.
$('inbox-list').addEventListener('keydown', (e) => {
  if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key) || e.altKey || e.ctrlKey || e.metaKey) return;
  const rows = [...$('inbox-list').querySelectorAll('button')];
  const at = rows.indexOf(document.activeElement);
  if (at < 0) return;
  e.preventDefault();
  if (e.key === 'ArrowUp' && at === 0) { $('inbox-find').focus(); return; }
  const next = e.key === 'Home' ? 0 : e.key === 'End' ? rows.length - 1 : Math.max(0, Math.min(rows.length - 1, at + (e.key === 'ArrowDown' ? 1 : -1)));
  rows[next]?.focus();
});
window.addEventListener('noise:inbox-close', () => closeInbox({ back: true }));
window.addEventListener('noise:servers', () => { if (store) renderInbox(); });
// Me strip: mute and deafen, in or out of a call.
$('me-mute').onclick = () => { media?.toggleSelfMute(); syncWorkspaceChrome(); };
$('me-deafen').onclick = () => { media?.toggleDeafen(); syncWorkspaceChrome(); };
$('voice-layout').onclick = () => openHeadMenu($('voice-layout'), true);
// A voice room's invite (rc.4): members to this room first, a link second.
$('voice-invite').onclick = (e) => {
  if (channel?.kind !== 'voice') return;
  if (mgmt) mgmt.openInviteMenu(e.currentTarget, channel.channel_id);
  else openInvite(channel.channel_id);
};
$('stage-view-grid').onclick = () => media?.setStageView('grid');
$('stage-view-stream').onclick = () => media?.setStageView('stream');
let voiceChatOpen = false;
function channelSupportsChat(ch) { return !!(ch && (ch.kind === 'text' || ch.kind === 'voice')); }
function syncVoiceChatLayout() {
  const voice = channel?.kind === 'voice';
  const toggle = $('voice-chat-toggle');
  const unreadDot = $('voice-chat-unread');
  const panel = $('chat-panel');
  const head = $('voice-chat-head');
  const split = $('stage-split');
  const drawer = voice && voiceChatOpen && !media?.theater && currentLayout() === 'narrow';
  if (voice) {
    if (toggle) {
      toggle.hidden = false;
      toggle.classList.toggle('is-active', voiceChatOpen);
      toggle.setAttribute('aria-pressed', String(voiceChatOpen));
      toggle.setAttribute('aria-controls', 'chat-panel');
    }
    // The room's chat has something new: the host's read state, as the
    // sidebar shows it.
    if (unreadDot) unreadDot.hidden = voiceChatOpen || !channelUnread(channel).bold;
    if (panel) panel.hidden = !voiceChatOpen;
    if (head) head.hidden = !voiceChatOpen;
    if ($('voice-chat-title')) $('voice-chat-title').textContent = channel.name + ' chat';
    if (split) split.classList.toggle('is-voice-chat', voiceChatOpen);
  } else {
    if (toggle) toggle.hidden = true;
    if (unreadDot) unreadDot.hidden = true;
    if (head) head.hidden = true;
    if (panel) panel.hidden = false;
    if (split) split.classList.remove('is-voice-chat');
  }
  if (drawer !== (panel.ariaModal === 'true')) {
    $('voice-chat-scrim').hidden = !drawer;
    if (drawer) {
      panel.setAttribute('role', 'dialog');
      panel.setAttribute('aria-modal', 'true');
      panel.setAttribute('aria-labelledby', 'voice-chat-title');
    } else {
      for (const attr of ['role', 'aria-modal', 'aria-labelledby']) panel.removeAttribute(attr);
    }
    syncCovered();
    if (drawer && !panel.contains(document.activeElement)) $('voice-chat-close').focus({preventScroll:true});
  }
}
function setVoiceChatOpen(open, focus = true) {
  if (!open && voiceChatOpen && channel?.kind === 'voice' && !feedPinned && !feedHold) {
    const place = feedPlace();
    if (place.key) feedHold = place;
  }
  voiceChatOpen = !!open;
  readChanged();
  if (voiceChatOpen && channel?.kind === 'voice') {
    if (media?.theater) media.setTheater(false);
    syncVoiceChatLayout();
    const current = store;
    if (current && navigator.onLine) current.syncOne(channel.channel_id).catch(() => {});
    // Let a tap on the field itself request the on-screen keyboard.
    renderFeed().then(() => {
      if (focus && voiceChatOpen && !$('message').disabled && currentLayout() !== 'phone' && !matchMedia('(pointer:coarse)').matches) $('message').focus();
    }).catch(() => {});
  } else {
    syncVoiceChatLayout();
  }
}
$('voice-chat-toggle')?.addEventListener('click', e => setVoiceChatOpen(!voiceChatOpen, e.pointerType !== 'touch'));
$('voice-chat-scrim').onclick = () => $('voice-chat-close').click();
$('voice-chat-close')?.addEventListener('click', () => { setVoiceChatOpen(false); $('voice-chat-toggle').focus(); });
$('return-to-voice-btn').onclick = () => {
  if (media?.call) media.openRoom?.(media.call.channel);
};
window.addEventListener('noise:layout', () => { setDrawer(); syncVoiceChatLayout(); });
window.addEventListener('noise:search-drawer', () => {
  if (document.body.dataset.navOpen === 'true' && !navIsDrawer()) setDrawer();
  if (store && search.covers()) syncNavFold();
});
window.addEventListener('noise:server-name', () => {
  if (store && channelSupportsChat(channel)) renderFeed().catch(() => {});
});
document.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape' && !(e.key === 'PageUp' && e.shiftKey)) return;
  // Fixed keys go through the one in-app key rule too (shortcuts.mjs
  // inAppKey): never while an IME is composing (its Esc cancels the
  // composition), never under a modal dialog. They are meant to work in
  // text fields as well (inFields).
  if (!inAppKey(e, { inFields: true })) return;
  // Something open over the feed (a dialog, menu, card or picker) takes
  // the key, wherever focus is: Esc closes the topmost one (the browser
  // closes a popover or a modal dialog; a menu with its own Esc first) and
  // does nothing else. The same rule decides whether the feed can be read.
  if (e.key === 'Escape' && document.body.dataset.cover === 'nav' && search.covers() && !document.querySelector(':popover-open')) {
    e.preventDefault();
    setDrawer();
    return;
  }
  if (overlayOpen()) return;
  // The phone's room chat is part of the page, not a dismissible drawer.
  // Leave the key to Stats even after Tab has moved outside the picture.
  if (e.key === 'Escape' && media?.lastStats?.statsBox?.isConnected && !media.lastStats.statsBox.hidden) return;
  if (e.key === 'Escape' && channel?.kind === 'voice' && voiceChatOpen && currentLayout() !== 'phone') {
    e.preventDefault();
    setVoiceChatOpen(false);
    $('voice-chat-toggle').focus();
    return;
  }
  if (e.key === 'PageUp') {
    if (chatVisible() && jumpToNew()) e.preventDefault();
    return;
  }
  // Esc that closes a drawer only closes it: dismissing a panel never
  // marks anything read.
  const drawer = document.body.dataset.navOpen === 'true' || document.body.dataset.peopleOpen === 'true';
  setDrawer();
  // Otherwise Esc marks the open channel read (not while typing in another
  // field, nor when a handler before this one used the key). A search's
  // window of older messages goes first, back to the present, reading
  // nothing (leaveContextWindow).
  const field = e.target.closest?.('input, textarea, select, [contenteditable]');
  if (!drawer && !e.defaultPrevented && (!field || field.id === 'message') && !$('feed-wrap').closest('[hidden]')) {
    if (contextWindow.open(channel?.channel_id)) leaveContextWindow();
    else clearNew();
  }
});

// Only a separate voice list can distinguish a publisher outside voice.
function paintOccupant(row) {
  const self = row.hasAttribute('data-self');
  const call = self && media?.call?.channel === Number(row.dataset.roomId) ? media.call : null;
  let mark = '', description = '';
  if (row.hasAttribute('data-share-only')) {
    mark = 'monitor'; description = 'Streaming without joining the call';
  } else if (row.hasAttribute('data-server-muted')) {
    mark = 'moderator'; description = 'Muted by a moderator';
  } else if (call && media.deafened) {
    mark = 'headoff'; description = 'Deafened';
  } else if (call?.listening) {
    mark = 'head'; description = 'Listening only · Mic off';
  } else if (call ? call.muted : row.hasAttribute('data-reported-muted')) {
    mark = 'micoff'; description = 'muted';
  } else if (row.hasAttribute('data-unknown-mic')) {
    description = 'Mic status unknown';
  }
  if (row.dataset.micState === description) return;
  row.dataset.micState = description;
  const icons = row.querySelector('.icons'), open = row.querySelector('.occupant-open');
  icons.querySelector('.occupant-state')?.remove();
  if (mark) {
    const state = mark === 'moderator' ? serverMutedMark() : svgUse(mark, 'occupant-muted-icon xs');
    state.classList.add('occupant-state');
    state.setAttribute('aria-hidden', 'true');
    icons.prepend(state);
  }
  const who = open.dataset.name + (description ? ', ' + description : '');
  open.title = who;
  open.setAttribute('aria-label', who + (!description && row.classList.contains('is-speaking') ? ', speaking' : '') + ', open profile');
}

function bindSidebar() {
  const nav = $('navigation'), jump = $('jump'), hint = jump.querySelector('.kbd');
  const label = document.createRange();
  label.selectNodeContents(jump.querySelector('.jl'));
  const reveal = $('profile-reveal'), readout = $('profile-readout');
  const meta = $('me-strip').querySelector('.self-meta');
  const opened = () => readout.matches(':popover-open');
  function placeReadout() {
    if (opened()) placePopup(readout, { anchor: reveal.getBoundingClientRect(), side: 'above-left', capHeight: true });
  }
  // At 232 px the inline text returns, but a long name or activity can
  // still be clipped. Keep one accessible copy and a way to read both.
  function fitIdentity() {
    const clipped = meta.hidden || [...meta.children].some(el => el.scrollWidth > el.clientWidth);
    const available = nav.hasAttribute('data-docked') && clipped;
    const moveFocus = !available && document.activeElement === reveal;
    if (!available && opened()) readout.hidePopover();
    reveal.hidden = !available;
    if (available) meta.setAttribute('aria-hidden', 'true');
    else meta.removeAttribute('aria-hidden');
    if (moveFocus) $('me-controls').querySelector('button:enabled')?.focus({ preventScroll: true });
    placeReadout();
  }
  function identity() {
    const name = $('user-name').textContent, state = $('user-status').textContent;
    reveal.title = name + ' · ' + state;
    readout.firstElementChild.textContent = name;
    readout.lastElementChild.textContent = state;
    fitIdentity();
  }
  reveal.popoverTargetElement = readout;
  readout.ontoggle = () => {
    reveal.setAttribute('aria-expanded', String(opened()));
    placeReadout();
  };
  reveal.onblur = () => { if (opened()) readout.hidePopover(); };
  followViewport(placeReadout);
  new MutationObserver(identity).observe(meta, { childList: true, subtree: true, characterData: true });

  // Keep the hint measurable when it doesn't fit. Measure the actual glyphs
  // independently of the available space in the flex item.
  function fitJump() {
    const field = jump.getBoundingClientRect();
    const css = getComputedStyle(jump);
    const space = field.right - parseFloat(css.paddingRight) - parseFloat(css.borderRightWidth)
      - jump.querySelector('.jl').getBoundingClientRect().left;
    hint.classList.toggle('no-room', nav.hasAttribute('data-docked') &&
      label.getBoundingClientRect().width + parseFloat(css.columnGap) + hint.getBoundingClientRect().width > space);
  }
  function layout() {
    const docked = !navIsDrawer(), width = nav.getBoundingClientRect().width;
    const narrow = docked && width > 0 && width < 232;
    nav.toggleAttribute('data-docked', docked);
    nav.toggleAttribute('data-tight', narrow);
    meta.hidden = narrow;
    fitIdentity();
    fitJump();
    syncLiveTags();
    if (media?.call) media.paintStatus(media.call);
  }
  new ResizeObserver(layout).observe(nav);
  new ResizeObserver(fitJump).observe(hint);
  new ResizeObserver(fitIdentity).observe(meta);
  new MutationObserver(layout).observe(document.body, { attributes: true, attributeFilter: ['data-layout', 'data-search', 'data-search-drawer'] });
  document.fonts.addEventListener('loadingdone', fitJump);
  document.fonts.addEventListener('loadingdone', fitIdentity);
  coarsePointer.addEventListener('change', layout);
  identity();
  layout();
}
const touchSidebar = () => !navIsDrawer() && coarsePointer.matches;

// Mirror the room’s watch action so Watch never fronts a Stop action.
function liveWatchAction(live) {
  return live.closest('.live-room')?.querySelector('.room-media-actions .media-source[data-member-id="' + live.dataset.memberId + '"] [data-action="watch-stream"]');
}
// W200: at the two-stream limit, Watch asks which stream to replace.
function replaceFromTag(live) {
  const watch = liveWatchAction(live);
  if (!watch || !(media?.watching.size >= 2) || watch.getAttribute('aria-pressed') === 'true') return false;
  const room = Number(live.closest('.room-member').dataset.roomId), member = Number(live.dataset.memberId);
  const track = liveTrack(room, member);
  if (track) media.chooseReplacement(room, track, live);
  else status('That stream has ended.');
  return true;
}
function syncLiveTags() {
  for (const live of $('channels').querySelectorAll('button.occupant-live-tag')) {
    const watch = liveWatchAction(live);
    const name = live.closest('.room-member')?.querySelector('.occupant-name')?.textContent || 'Member';
    const watching = watch?.getAttribute('aria-pressed') === 'true';
    const self = Number(live.dataset.memberId) === settings?.me?.member_id;
    const limit = !self && !watching && !!watch && media?.watching.size >= 2;
    const label = self ? 'Your live stream · Open room' : !watch ? name + '’s stream unavailable'
      : limit ? 'Watch ' + name + '’s stream · Two-stream limit reached. Choose a stream to replace.'
      : (watching ? 'Stop watching ' : 'Watch ') + name + '’s stream';
    live.toggleAttribute('data-limit', limit);
    if (limit) live.setAttribute('aria-haspopup', 'dialog');
    else live.removeAttribute('aria-haspopup');
    live.setAttribute('aria-label', label);
    // Your own tag: its tooltip carries your share's detail (encoder, codec,
    // rate), which no longer runs under your row (rc.4 owner feedback).
    const own = Number(live.dataset.memberId) === settings?.me?.member_id && share?.active?.live && share.active.status;
    live.title = own ? 'You’re live · ' + share.active.status : label;
    live.setAttribute('aria-pressed', String(watching));
  }
}
// ------------------------------------------------------------ permissions drive the UI (rc.4)
// Why this member may not post in the open channel (null: they may).
// Linked direct messages across servers (cross-dm.mjs, W113–W114): the
// home conversation, read-only earlier conversations and your Noise ID.
const crossDm = createCrossDm({
  $, element,
  host: (cmd) => store.host('cross_dm', cmd),
  me: () => settings?.me,
  features: () => store?.who?.reply?.features,
  serverName: () => serverName(),
  status: (text) => status(text),
  locked: () => !store || sessionLocked,
  // A route or link changed: the composer's say, the inbox and an open card.
  changed: () => {
    if (channel?.isDm && !!sendBlocked(channel) !== ($('compose-form').dataset.blocked === 'true')) { composerPlaceholder(); renderFeed().catch(() => {}); }
    renderInbox();
  },
  select: (id) => {
    const dm = dmList.find((d) => d.channel_id === id);
    if (!dm) return false;
    selectChannel(dm);
    setDrawer();
    return true;
  },
  openInbox: () => openInbox({ drawer: true }),
  // A member card reads a contact's Noise ID from your DM with them.
  dmWith: (memberId) => dmList.find((d) => d.peer_id === memberId) || null,
  profileChanged: () => refreshMemberCard(),
  // The bar went away under keyboard focus: the composer, or the DM's row.
  restFocus: () => (!$('message').disabled && $('message').checkVisibility?.() !== false ? $('message') : sidebarRow(channel?.channel_id)),
});
function sendBlocked(c = channel) {
  if (c?.isDm) return crossDm.sendBlocked(c);
  if (!c || c.isDm || c.peer_id != null || !mgmt?.state.loaded) return null;
  return mgmt.canIn(c.channel_id, 'send_messages') ? null : 'You can’t send messages in this channel';
}
// Whether this member may delete and pin others' messages in a server
// channel: manage_messages there (rc.4), the rank until my_permissions is in.
// Undefined in a direct message (threads.mjs canPin: both may pin).
function managesMessages(c) {
  if (!c || c.isDm || c.peer_id != null) return undefined;
  if (mgmt?.state.loaded) return mgmt.canIn(c.channel_id, 'manage_messages');
  return ['owner', 'moderator'].includes(settings?.me?.rank);
}
function canManageMessages(c) {
  return managesMessages(c) ?? ['owner', 'moderator'].includes(settings?.me?.rank);
}
// The thread pane's composer follows its channel's send permission, as
// the main one does: disabled, saying why.
function gateThreadComposer() {
  const input = $('thread-message');
  const blocked = threadView.channel == null ? null : sendBlocked(channelById(threadView.channel));
  input.disabled = sessionLocked || !!blocked;
  if (!input.dataset.placeholder) input.dataset.placeholder = input.placeholder;
  input.placeholder = blocked || input.dataset.placeholder;
  for (const id of ['thread-attach', 'thread-emoji', 'thread-gif']) $(id).disabled = sessionLocked || !!blocked;
}
// Why this member may not join a voice channel (null: they may).
function joinBlock(id, { accessOnly = false, ignoreChannel = null } = {}) {
  // A share on another device is visible in the room catalog even when
  // this client has no picker or local capture. Check before opening a mic.
  if (!accessOnly) {
    const leaving = ignoreChannel ?? media?.pendingMove?.from ?? null;
    if (share?.active && share.active.channel !== id && share.active.channel !== leaving) return 'Stop sharing before joining a different call.';
    for (const room of media?.rooms.values() ?? []) {
      if (!room.unavailable && room.channel !== id && room.channel !== leaving && liveTrack(room.channel, media.memberId))
        return 'Stop sharing before joining a different call.';
    }
  }
  if (!mgmt?.state.loaded) return null;
  if (!mgmt.canIn(id, 'view_channels')) return 'You can’t see this voice channel any more.';
  return mgmt.canIn(id, 'connect_voice') ? null : 'You don’t have permission to connect to this voice channel.';
}
function joinVoiceRoom(id) {
  const room = settings?.channels?.find((c) => c.channel_id === id && c.accessible && c.kind === 'voice');
  if (!room || !media) { status('That voice channel is no longer available.'); return; }
  selectChannel(room); setDrawer();
  if (media.call?.channel === id) return;
  const blocked = joinBlock(id);
  if (blocked) { status(blocked); return; }
  media.joinExplicit(id);
}
// Invites: link invites need create_invites (and, for anyone but the owner,
// an account); until my_permissions is in, an account or the owner's rank.
function applyInviteScope() {
  const who = settings?.me;
  if (!who) return;
  const allowed = mgmt?.state.loaded
    ? (mgmt.isOwner() || (!!who.username && mgmt.can('create_invites')))
    : (!!who.username || who.rank === 'owner');
  $('invite-friend').hidden = !allowed;
  // The sidebar's invite; the phone header's also invites members to a
  // voice room (syncWorkspaceChrome).
  $('side-invite').hidden = $('invite-friend').hidden;
  $('head-invite').hidden = $('invite-friend').hidden && !(channel?.kind === 'voice' && mgmt);
}
// Go live, the soundboard and the microphone follow the call's channel's
// permissions and a moderator's server mute: shown, disabled, with why.
function gateCallControls() {
  const call = media?.call;
  const id = call?.channel;
  const gate = (selector, reason) => {
    for (const b of document.querySelectorAll(selector)) {
      if (reason) {
        if (!b.disabled || b.dataset.gate !== reason) { b.dataset.gate = reason; b.disabled = true; b.title = reason; b.setAttribute('aria-description', reason); }
      } else if (b.dataset.gate) {
        delete b.dataset.gate;
        b.removeAttribute('aria-description');
        b.disabled = false;
        // Its own state comes back from its owner.
        share?.draw?.();
      }
    }
  };
  const loaded = id != null && mgmt?.state.loaded;
  const muted = !!settings?.me?.server_muted;
  gate('[data-action="share-voice-screen"]', loaded && !mgmt.canIn(id, 'stream') ? 'You don’t have permission to go live in this channel' : null);
  gate('[data-action="open-soundboard"], [data-action="dock-soundboard"]',
    muted ? 'A moderator muted you, so you can’t play sounds' : loaded && !mgmt.canIn(id, 'speak') ? 'You don’t have permission to speak in this channel' : null);
  const meMute = $('me-mute');
  if (muted && call && !call.listening) {
    meMute.disabled = true;
    meMute.classList.add('is-server-muted');
    meMute.title = meMute.dataset.title = 'Muted by a moderator. You can’t unmute until they unmute you.';
    meMute.setAttribute('aria-label', 'Muted by a moderator');
    meMute.setAttribute('aria-pressed', 'true');
    meMute.querySelector('use')?.setAttribute('href', '#i-micoff');
  } else meMute.classList.remove('is-server-muted');
}
// my_permissions changed: everything it decides is drawn again.
function permissionsApplied(current) {
  if (store !== current || !settings) return;
  refreshContextMenu();
  settings.refreshScope();
  applyInviteScope();
  permissionsChanged();
  syncWorkspaceChrome();
  media?.drawStage?.();
  // The composer only when its say changed; the list is drawn by the
  // refresh that read these (or the change that asked for one).
  if (channel && !!sendBlocked(channel) !== ($('compose-form').dataset.blocked === 'true')) { composerPlaceholder(); renderFeed().catch(() => {}); }
  if (threadView.channel != null) { gateThreadComposer(); syncThreadSend(); }
}
function syncWorkspaceChrome() {
  if (!store) return;
  syncLiveTags();
  syncEventRows();
  syncNavFold();
  paintMutedBell();
  const voice = channel?.kind === 'voice';
  const summary = voice ? media?.stageSummary(channel.channel_id) : null;
  // In a voice room members can be invited to it without a link (rc.4):
  // the phone header's Invite opens that menu too.
  const voiceInvites = voice && !!mgmt;
  $('side-invite').hidden = $('invite-friend').hidden;
  $('head-invite').hidden = $('invite-friend').hidden && !voiceInvites;

  // Header: icon live tint, topic slot, view switcher. The slot shows the
  // channel's topic (plain text, truncated by CSS). A voice room shows no
  // count of its own there (rc.4 owner feedback: "2 in voice · 1 live"
  // repeated the sidebar's roster and LIVE tags).
  $('channel-symbol-wrap').classList.toggle('is-live', !!(voice && media?.call?.channel === channel?.channel_id));
  let topic = '';
  if (voice) {
    const showSwitcher = !!summary?.hasWatched;
    $('stage-view-switcher').hidden = !showSwitcher;
    $('voice-layout').hidden = !showSwitcher;
    $('voice-invite').hidden = $('invite-friend').hidden && !voiceInvites;
    if (showSwitcher) {
      const grid = $('stage-view-grid');
      const left = summary.multiple ? 'Equal' : 'Grid';
      if (grid.querySelector('span').textContent !== left) {
        grid.querySelector('span').textContent = left;
        grid.querySelector('use').setAttribute('href', '#i-' + left.toLowerCase());
        grid.setAttribute('aria-label', summary.multiple ? 'Equal streams' : 'Participant grid');
      }
      $('stage-view-grid').classList.toggle('is-active', !summary.isStreamFocus);
      $('stage-view-grid').setAttribute('aria-pressed', String(!summary.isStreamFocus));
      $('stage-view-stream').classList.toggle('is-active', summary.isStreamFocus);
      $('stage-view-stream').setAttribute('aria-pressed', String(summary.isStreamFocus));
      $('voice-layout').title = 'Layout: ' + (summary.isStreamFocus ? 'Focus' : left);
      $('voice-layout').setAttribute('aria-label', 'Layout: ' + left + ' or Focus');
    }
  } else {
    $('voice-layout').hidden = $('voice-invite').hidden = true;
    $('stage-view-switcher').hidden = true;
    if (channel?.isDm) topic = 'Direct message';
    else if (channel?.private) topic = 'Private channel';
  }
  const ownTopic = typeof channel?.topic === 'string' ? channel.topic.trim() : '';
  if (ownTopic && (!voice || !topic)) topic = ownTopic;
  // The voice panel's Call button is the way back to the stage.
  $('return-to-voice-btn').hidden = true;
  $('channel-topic').textContent = topic;
  $('channel-topic').title = topic;
  document.body.dataset.channelKind = voice ? 'voice' : channel ? 'text' : '';
  document.body.dataset.inCall = String(!!media?.call?.connected);

  // Me strip: presence, and mute / deafen (they work in or out of a call).
  const me = settings?.me;
  if (me && !sessionLocked) {
    // Presence only; the voice panel names the room.
    let activity = navigator.onLine ? 'Online' : 'Offline';
    if (navigator.onLine) {
      if (media?.deafened) activity = 'Online · deafened';
      else if (media?.call ? media.call.muted : media?.premuted) activity = 'Online · muted';
      else if (media?.call?.listening) activity = 'Online · listening';
    }
    if ($('user-status').textContent !== activity) $('user-status').textContent = activity;
    $('me-strip').dataset.presence = navigator.onLine ? 'online' : 'offline';
  }
  const call = media?.call;
  const restricted = call && !call.listening && media.serverMuted?.();
  const micOff = !!(call ? (restricted || call.muted || call.listening || media.deafened) : (media?.premuted || media?.deafened));
  const deaf = !!media?.deafened;
  const meMute = $('me-mute'), meDeafen = $('me-deafen');
  if (call?.listening) meMute.removeAttribute('aria-pressed');
  else meMute.setAttribute('aria-pressed', String(micOff));
  meMute.classList.toggle('bad', micOff && !call?.listening);
  meMute.disabled = !!restricted || deaf && !call?.connected;
  meMute.classList.toggle('held-by-deafen', deaf);
  const muteWord = call?.listening ? 'Turn on microphone' : restricted ? 'Muted by a moderator' : deaf ? call?.connected ? 'Undeafen and unmute' : 'Muted while deafened' : micOff ? 'Unmute' : 'Mute';
  meMute.setAttribute('aria-label', muteWord);
  meMute.title = meMute.dataset.title = muteWord;
  meMute.querySelector('use')?.setAttribute('href', micOff ? '#i-micoff' : '#i-mic');
  const railMic = $('rail-mic');
  railMic.disabled = !call || meMute.disabled;
  railMic.title = railMic.dataset.title = call ? muteWord : 'Not in a call';
  railMic.setAttribute('aria-label', railMic.title);
  if (call?.listening) railMic.removeAttribute('aria-pressed');
  else railMic.setAttribute('aria-pressed', String(!!call && micOff));
  railMic.querySelector('use')?.setAttribute('href', !call || micOff ? '#i-micoff' : '#i-mic');
  meDeafen.setAttribute('aria-pressed', String(deaf));
  meDeafen.classList.toggle('bad', deaf);
  meDeafen.setAttribute('aria-label', deaf ? 'Undeafen' : 'Deafen');
  meDeafen.dataset.title = deaf ? 'Undeafen' : 'Deafen';
  // Their keys come from this device's keybinds (and the Windows app's
  // global keys).
  paintHints($('me-controls'));
  meDeafen.querySelector('use')?.setAttribute('href', deaf ? '#i-headoff' : '#i-head');
  // The palette lists mute and deafen from these buttons: it follows the
  // same media-state signal (media.onStateChange lands here).
  palette?.refresh();

  // A local toggle can arrive ahead of the next room presence.
  if (me) {
    for (const row of $('channels').querySelectorAll('.room-member[data-self]')) paintOccupant(row);
  }
  gateCallControls();
  drawStatusline();
}

// Statusline (mockup .sl). Minimal: the call room and ping, or "Not in a call
// · <server>". On call screens (a voice room is open) it adds the watched
// stream, voice audio and host · version. Hidden by Appearance → Statusline.
let statusStats = null, statusTimer = null, statusPolling = false, statusPeriod = 0;
function stopStatusline() {
  clearInterval(statusTimer);
  statusTimer = null;
  statusPeriod = 0;
  statusStats = null;
}
async function pollStatusline() {
  if (statusPolling || !media || document.hidden || !statusTimer) return;
  const timer = statusTimer, healthOnly = statusPeriod === 4000;
  statusPolling = true;
  let stats;
  try {
    stats = await media.connectionStats({ healthOnly });
  } catch {
    stats = null;
  } finally {
    statusPolling = false;
  }
  if (timer !== statusTimer) return;
  if (healthOnly) {
    // The call paints its own signal and warning. Leave the hidden bar alone.
    if (currentLayout() === 'phone') syncMobile({ media, channel, server: serverName() });
    return;
  }
  statusStats = stats;
  drawStatusline();
}
function drawStatusline() {
  const call = media?.call?.connected ? media.call : null;
  const watching = !!media?.watching?.size;
  const detailed = channel?.kind === 'voice' && (!!call || watching);
  // Connection details can also open from the call controls or the palette
  // while the optional statusline is off. Share one poller between both.
  const wantStats = !!(call || watching) && !document.hidden &&
    (document.body.dataset.statusline !== 'off' || media.connectionPop?.matches(':popover-open'));
  // Loss and ping belong to the call even with the optional readout off.
  // Never run a second sampler, or wake one for a hidden page or idle watch.
  const period = wantStats ? 2000 : call && !document.hidden ? 4000 : 0;
  if (period !== statusPeriod) {
    stopStatusline();
    if (period) {
      statusPeriod = period;
      statusTimer = setInterval(pollStatusline, period);
      pollStatusline();
    }
  }
  const stats = wantStats ? statusStats : null;
  const callSeg = $('sl-call');
  callSeg.classList.toggle('is-idle', !call);
  const text = $('sl-call-text');
  if (call) {
    const room = element('span', call.name, 'g');
    text.replaceChildren(room, document.createTextNode(stats?.rtt != null ? ' · ' + stats.rtt + ' ms' : ''));
    callSeg.title = 'Connection details · ' + call.name;
  } else if (media?.call?.net === 'failed') {
    text.replaceChildren(element('span', media.call.name, 'r'), document.createTextNode(' · disconnected'));
    callSeg.title = 'Connection details · ' + media.call.name;
  } else if (media?.call) {
    // Joining or reconnecting: the dock says so, and so does this line
    // (mockup parts › conn: Connecting in --fg, Reconnecting in red).
    const retry = media.call.net === 'retry';
    text.replaceChildren(element('span', media.call.name, retry ? 'r' : ''), document.createTextNode(retry ? ' · reconnecting…' : ' · connecting…'));
    callSeg.title = media.call.name;
  } else {
    text.textContent = 'Not in a call · ' + serverName();
    callSeg.title = 'Connection details';
  }
  const stream = stats?.stream;
  const own = share?.active?.live && share.active.channel === channel?.channel_id ? share.active : null;
  $('sl-stream').hidden = !(detailed && (own || stream));
  $('sl-stream').querySelector('use').setAttribute('href',own ? '#i-radio' : '#i-eye');
  if (own) {
    const codec = own.metrics?.codec;
    const rest = sendMetrics(own,true);
    if (codec) $('sl-stream-text').replaceChildren('You · ',element('span',codec.toUpperCase(),'a'),rest.slice(codec.length));
    else $('sl-stream-text').textContent = 'You · ' + (rest || own.status);
  } else if (stream) {
    const parts = [stream.name + ' · '];
    const codec = element('span', stream.codec || '—', 'a');
    const rest = [
      stream.width && stream.height ? stream.width + '×' + stream.height : '',
      stream.fps ? stream.fps + ' fps' : '',
      stream.mbps != null ? stream.mbps.toFixed(1) + ' Mbps' : '',
      stream.buffer != null ? stream.buffer + ' ms buffer' : '',
    ].filter(Boolean).join(' · ');
    $('sl-stream-text').replaceChildren(parts[0], codec, rest ? ' ' + rest : '');
  }
  $('sl-audio').hidden = !(detailed && stats?.audio);
  if (stats?.audio) $('sl-audio-text').textContent = stats.audio.codec + ' ' + stats.audio.khz + ' kHz' + (stats.audio.loss != null ? ' · ' + stats.audio.loss.toFixed(1) + ' % loss' : '');
  $('sl-host').hidden = !detailed;
  $('sl-host-text').textContent = location.host + (serverInfo.version ? ' · v' + serverInfo.version : '');
  // The phone layout's call pill, header chip and call screen (mobile.mjs).
  syncMobile({ media, channel, server: serverName() });
}
// Connection details are open to a connected call and to one that failed
// (the details then say why).
const detailsOpen = () => !!media?.call && (media.call.connected || media.call.net === 'failed');
$('sl-call').onclick = () => {
  if (detailsOpen()) media.openConnection($('sl-call'));
};
window.addEventListener('noise:connection', e => { if (detailsOpen()) { e.preventDefault(); media.openConnection(); } });
window.addEventListener('noise:statusline', () => drawStatusline());
document.addEventListener('toggle', e => {
  if (e.target === media?.connectionPop) drawStatusline();
}, true);
document.addEventListener('visibilitychange', () => drawStatusline());

// Last rendered roster, so presence ticks and refreshes only rebuild
// #online-members when a row would actually change.
let onlineView = { signature: '', nodes: [] };
let offlineExpanded = false;
// Long offline lists show two names and "Show N more" (mockup).
const OFFLINE_PREVIEW = 2;
const peopleHeading = $('people-heading');
peopleHeading.replaceChildren(svgUse('users', 's'), element('span', peopleHeading.textContent));
function voiceActivity(info) {
  if (info.isStreamOnly) return 'Streaming · ' + info.roomName;
  if (info.isStreaming) return 'Streaming in ' + info.roomName;
  if (info.serverMuted) return 'In voice · muted';
  if (info.isDeafened) return 'In voice · deafened';
  if (info.isListening) return 'In voice · listening';
  if (info.isMuted) return 'In voice · muted';
  return 'In voice';
}
function memberActivity(info) {
  if (info.isStreamOnly) return 'Streaming without joining the call in ' + info.roomName;
  return (info.isStreaming ? 'Streaming in ' : 'In ') + info.roomName;
}
function memberRow(member, { voiceInfo = null, offline = false } = {}) {
  const row = element('div', '', 'member' + (offline ? ' is-offline' : ''));
  const avatarWrap = element('span', '', 'member-avatar-wrap');
  const dot = element('span', '', 'member-dot' + (offline ? ' is-off' : ''));
  dot.setAttribute('aria-hidden', 'true');
  avatarWrap.append(settings.badge('member', member), dot);
  row.append(avatarWrap);
  if (member.rank === 'owner') {
    // The crown is the role; the dot is presence. The row's label says both.
    const crown = svgUse('crown', 'member-crown xs');
    const wrap = element('span', '', 'member-role');
    wrap.title = 'Owner';
    wrap.append(crown);
    row.append(wrap);
  }
  let activity = '';
  if (voiceInfo) activity = voiceActivity(voiceInfo);
  else if (!offline) {
    const role = roleLabelFor(member.member_id, member.rank);
    activity = role && role !== 'Owner' ? role : '';
  }
  if (activity) {
    const line = element('span', activity, 'member-activity' + (voiceInfo?.isStreaming ? ' is-live' : ''));
    if (voiceInfo?.isStreamOnly) line.prepend(svgUse('monitor'));
    row.append(line);
  }
  // The display name stays the row's last child (browser tests read it).
  const nameEl = element('span', member.display_name, 'member-name');
  if (member.member_id === settings?.me?.member_id) nameEl.dataset.self = 'true';
  row.dataset.memberId = String(member.member_id);
  row.tabIndex = 0;
  row.setAttribute('role', 'button');
  const detail = voiceInfo?.isStreaming ? memberActivity(voiceInfo) : offline ? 'offline' : activity || 'online';
  row.setAttribute('aria-label', member.display_name + (member.rank === 'owner' ? ', owner' : '') + ', ' + detail);
  if (voiceInfo?.isStreaming) row.title = member.display_name + ' · ' + detail;
  row.setAttribute('aria-haspopup', 'dialog');
  row.setAttribute('aria-expanded', 'false');
  row.dataset.ctl = 'member:' + member.member_id + ':row';
  row.onclick = (e) => openMemberCard(member.member_id, row, e);
  row.oncontextmenu = (e) => { e.preventDefault(); openMemberMenu(member.member_id, row, e); };
  row.onkeydown = (e) => {
    if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openMemberCard(member.member_id, row, e); }
  };
  row.append(nameEl);
  return row;
}
function drawOnlineMembers(online, emptyMessage = 'No members online.') {
  const myId = settings?.me?.member_id;
  const onlineIds = new Set(online.map((m) => m.member_id));
  const offline = online.length
    ? [...profiles.values()].filter((m) => !onlineIds.has(m.member_id))
      .sort((a, b) => a.display_name.localeCompare(b.display_name))
    : [];
  const voice = online.map((m) => [m, media?.memberVoiceInfo(m.member_id) ?? null]);
  const signature = JSON.stringify([emptyMessage, myId, offlineExpanded, voice,
    offline.map((m) => [m.member_id, m.display_name, m.rank, m.avatar_hash])]);
  const root = $('online-members');
  const count = online.length + offline.length;
  if (signature === onlineView.signature && onlineView.nodes.length &&
      onlineView.nodes.length === root.childElementCount && onlineView.nodes.every((n) => n.parentNode === root)) {
    return;
  }
  $('roster-count').textContent = count ? String(count) : '';
  $('roster-count').toggleAttribute('data-long', count >= 100);
  peopleHeading.title = count ? 'Members · ' + count : 'Members';
  peopleHeading.setAttribute('aria-label', peopleHeading.title);
  const group = (title, rows, extra) => {
    const node = element('section', '', 'member-group');
    const heading = element('h3', title);
    heading.dataset.count = String(rows.length + (extra || 0));
    node.append(heading, ...rows);
    return node;
  };
  const nodes = [];
  // In voice: one group per room, members in the order they joined (as the
  // sidebar roster lists them).
  const rooms = new Map();
  const streaming = [];
  const rest = [];
  for (const [member, info] of voice) {
    if (!info) { rest.push(member); continue; }
    if (info.isStreamOnly) { streaming.push(memberRow(member, { voiceInfo: info })); continue; }
    if (!rooms.has(info.channelId)) rooms.set(info.channelId, []);
    rooms.get(info.channelId).push([member, info]);
  }
  for (const entries of rooms.values()) {
    entries.sort((a, b) => a[1].order - b[1].order);
    nodes.push(group('In ' + entries[0][1].roomName, entries.map(([member, info]) => memberRow(member, { voiceInfo: info }))));
  }
  if (streaming.length) nodes.push(group('Streaming only', streaming));
  if (rest.length) nodes.push(group('Online', rest.map((m) => memberRow(m))));
  if (offline.length) {
    const shown = offlineExpanded || offline.length <= OFFLINE_PREVIEW + 1 ? offline : offline.slice(0, OFFLINE_PREVIEW);
    const node = group('Offline', shown.map((m) => memberRow(m, { offline: true })), offline.length - shown.length);
    if (shown.length < offline.length) {
      const more = element('button', 'Show ' + (offline.length - shown.length) + ' more', 'member-more');
      more.type = 'button';
      more.onclick = () => {
        offlineExpanded = true;
        drawOnlineMembers(lastOnlineMembers);
        $('online-members').querySelector('.member.is-offline:nth-of-type(' + (OFFLINE_PREVIEW + 1) + ')')?.focus();
      };
      node.append(more);
    }
    nodes.push(node);
  }
  if (!nodes.length) nodes.push(element('p', emptyMessage, 'empty'));
  root.replaceChildren(...nodes);
  onlineView = { signature, nodes };
  media?.applySpeakingClasses?.();
}

// Keep the same controls through presence updates, including a held slider
// or an invitation waiting for a second, deliberate activation.
function memberCardActions(card, memberId) {
  const actions = element('div', '', 'member-card-actions');
  const row = element('div', '', 'member-card-row');
  const action = (key, label, icon) => {
    const button = element('button', '', 'member-card-target');
    button.type = 'button';
    button.dataset.ctl = 'member:' + memberId + ':' + key;
    const face = element('span', icon ? '' : label, 'chrome-btn');
    if (icon) {
      face.classList.add('chrome-icon-btn');
      face.append(svgUse(icon));
      button.title = label;
      button.setAttribute('aria-label', label);
    }
    button.append(face);
    row.append(button);
    return button;
  };
  const message = action('message', 'Message');
  message.firstChild.classList.add('is-active');
  message.onclick = () => { card.hidePopover(); openDirectMessage(memberId); };
  const watch = action('watch', 'Watch');
  const moderate = action('moderate', 'Moderate', 'shield');
  moderate.setAttribute('aria-haspopup', 'menu');
  const send = element('button', '', 'chrome-btn member-card-destination');
  send.type = 'button';
  send.id = 'member-invitation';
  send.dataset.ctl = 'member:' + memberId + ':invite-voice';
  const note = element('span', '', 'member-card-destination');
  note.setAttribute('role', 'status');
  send.hidden = note.hidden = true;
  actions.append(send, note, row);

  const entries = () => mgmt?.memberEntries(memberId, card) || [];
  const invitation = (list) => list.find((x) => x?.key === 'invite-voice');
  const moderation = (list) => list.filter((x) => x !== 'sep' && x?.key !== 'invite-voice');
  moderate.onclick = () => openContextMenu(moderate, null, moderate.title, moderation(entries()));
  watch.onclick = () => {
    const info = media?.memberVoiceInfo(memberId);
    if (!info?.isStreaming) return;
    card.hidePopover();
    watchStream(info.channelId, memberId);
  };

  let destination = null;
  let sent = false;
  card.onkeydown = event => {
    if (!event.isComposing && event.key === 'Enter' && event.repeat) event.preventDefault();
  };
  send.onclick = async () => {
    if (!card.matches(':popover-open') || !card.contains(send) || send.hidden || sent || send.hasAttribute('aria-busy')) return;
    const invite = invitation(entries());
    if (!invite || invite.channelId !== destination || invite.label !== send.textContent) {
      refreshMemberCard();
      return;
    }
    send.setAttribute('aria-busy', 'true');
    const ok = await invite.run();
    send.removeAttribute('aria-busy');
    if (!send.isConnected) return;
    if (!ok) {
      if (send.hidden && card.matches(':popover-open')) refreshMemberCard();
      return;
    }
    sent = true;
    send.setAttribute('aria-disabled', 'true');
    send.textContent = 'Sent';
    note.textContent = 'Sent';
    if (send.hidden) note.hidden = false;
  };
  card.syncActions = (name, info) => {
    const list = entries(), invite = invitation(list);
    const active = document.activeElement;
    if (!sent && destination === null && note.hidden && invite) {
      destination = invite.channelId;
      send.textContent = invite.label;
      send.hidden = false;
    }
    if (!sent && destination !== null && (destination !== invite?.channelId || invite.label !== send.textContent)) {
      // W63: retire the whole target in place. Never retarget a pending tap.
      note.style.minHeight = send.offsetHeight + 'px';
      send.hidden = true;
      note.hidden = false;
      destination = null;
    }
    if (!sent && !note.hidden) {
      const room = media?.call?.connected && (media.rooms.get(media.call.channel)?.name || media.call.name);
      const text = send.hasAttribute('aria-busy') ? 'Sending…' : room ? 'Now in ' + room + ' · No invite sent' : 'Call changed · No invite sent';
      if (note.textContent !== text) note.textContent = text;
    }
    watch.hidden = !info?.isStreaming || !liveTrack(info.channelId, memberId);
    moderate.hidden = !moderation(list).length;
    moderate.title = 'Moderate ' + name;
    moderate.setAttribute('aria-label', moderate.title);
    if (active === send && send.hidden) message.focus({ preventScroll: true });
    else if (active?.hidden && row.contains(active)) message.focus({ preventScroll: true });
  };
  return actions;
}

// `refresh`: the open card drawn again from the current directory and
// presence (refreshMemberCard), in place.
function openMemberCard(memberId, anchor, event, { refresh = false } = {}) {
  const card = $('member-card');
  if (!card || !store || !settings) return;
  if (refresh && (!card.matches(':popover-open') || card.dataset.memberId !== String(memberId))) return;
  const profile = profiles.get(memberId) || lastOnlineMembers.find((m) => m.member_id === memberId);
  const name = profile?.display_name || members.get(memberId);
  if (!name) {
    if (refresh) card.hidePopover();
    return;
  }
  const isSelf = memberId === settings.me?.member_id;
  const online = lastOnlineMembers.find((m) => m.member_id === memberId);
  const voiceInfo = media?.memberVoiceInfo(memberId);

  const rank = profile?.rank || online?.rank;
  const customRoles = Array.isArray(profile?.roles) ? profile.roles : [];
  const sig = JSON.stringify([name, rank, customRoles, profile?.bio, profile?.joined_at, profile?.account, profile?.avatar_hash, crossDm.memberSig(memberId)]);
  const activity = voiceInfo ? memberActivity(voiceInfo) : online ? 'Online' : 'Offline';
  const detail = voiceInfo?.serverMuted || profile?.server_muted ? 'Muted by a moderator'
    : voiceInfo?.isDeafened ? 'Deafened' : voiceInfo?.isListening ? 'Listening only · Mic off'
    : voiceInfo?.isMuted ? 'Muted' : voiceInfo?.micUnknown ? 'Mic status unknown' : '';
  const syncStatus = (root) => {
    const status = root.querySelector('.member-card-status');
    const state = root.querySelector('.member-card-state');
    if (status.textContent !== activity) status.textContent = activity;
    status.classList.toggle('is-voice', !!voiceInfo);
    if (state.textContent !== detail) state.textContent = detail;
    state.hidden = !detail;
    root.querySelector('.member-card-dot').classList.toggle('is-online', !!(online || voiceInfo));
  };
  if (refresh && card.cardSig === sig) {
    syncStatus(card);
    card.syncActions?.(name, voiceInfo);
    placeMemberCard(card);
    return;
  }
  card.cardSig = sig;
  const head = element('div', '', 'member-card-head');
  const avatarWrap = element('span', '', 'member-card-avatar');
  avatarWrap.append(settings.badge('member', profile || { member_id: memberId, display_name: name }, name));
  const dot = element('span', '', 'member-card-dot' + (online || voiceInfo ? ' is-online' : ''));
  avatarWrap.append(dot);
  const identity = element('div', '', 'member-card-identity');
  const nameRow = element('div', '', 'member-card-name-row');
  nameRow.append(element('strong', name, 'member-card-name'));
  if (isSelf) nameRow.append(element('span', 'You', 'member-card-chip is-self'));
  identity.append(nameRow);

  const status = element('span', '', 'member-card-status');
  const state = element('span', '', 'member-card-state');
  status.id = 'member-activity';
  state.id = 'member-mic-state';
  card.setAttribute('aria-describedby', status.id + ' ' + state.id);
  identity.setAttribute('aria-live', 'polite');
  identity.append(status, state);
  head.append(avatarWrap, identity);
  syncStatus(head);

  const badges = element('div', '', 'member-card-roles');
  if (rank === 'owner') badges.append(element('span', 'Owner', 'member-card-chip is-accent'));
  else if (rank === 'moderator') badges.append(element('span', 'Moderator', 'member-card-chip is-accent'));
  const seen = new Set([...badges.children].map(el => el.textContent.toLowerCase()));
  if (profile?.account === false && rank !== 'owner') seen.add('guest');
  for (const role of customRoles) {
    const label = role.trim();
    const key = label.normalize('NFKC').toLowerCase();
    if (!label || seen.has(key)) continue;
    seen.add(key);
    badges.append(element('span', label, 'member-card-chip'));
  }
  if (!badges.childElementCount) badges.append(element('span', 'Member', 'member-card-chip'));
  if (profile && profile.account === false && rank !== 'owner') badges.append(element('span', 'Guest', 'member-card-chip is-muted'));

  const sections = [head, badges];

  if (profile?.bio) {
    const bioBox = element('div', '', 'member-card-section');
    bioBox.append(element('h4', 'About'), element('p', profile.bio, 'member-card-bio'));
    sections.push(bioBox);
  }

  if (profile?.joined_at) {
    const meta = element('p', 'Member since ' + joinedDate.format(profile.joined_at * 1000), 'member-card-meta');
    sections.push(meta);
  }
  const noiseId = isSelf ? null : crossDm.memberSection(memberId);
  if (noiseId) sections.push(noiseId);

  if (refresh) {
    // Only the directory details changed. The controls may own focus,
    // pointer capture, or a pending invitation to a particular room.
    card.querySelector('.member-card-details').replaceChildren(...sections);
    card.syncVolumeName?.(name);
    card.syncActions?.(name, voiceInfo);
    placeMemberCard(card);
    return;
  }
  const details = element('div', '', 'member-card-details');
  details.append(...sections);
  card.syncActions = card.syncVolumeName = card.onkeydown = null;
  if (!isSelf && media) {
    const volSection = element('div', '', 'member-card-section member-card-volume');
    const volHead = element('div', '', 'member-card-vol-head');
    const currentVol = media.getUserVolume(memberId);
    const volLabel = element('span', 'User volume · ' + currentVol + '%', 'member-card-vol-label tabular');
    const volControls = element('div', '', 'member-card-vol-actions');
    const muteBtn = element('button', '', 'member-card-target');
    const muteFace = element('span', '', 'chrome-btn chrome-icon-btn');
    muteBtn.append(muteFace);
    muteBtn.type = 'button';
    const resetBtn = element('button', 'Reset', 'member-card-reset');
    resetBtn.type = 'button';

    const slider = document.createElement('input');
    slider.type = 'range';
    slider.min = '0';
    slider.max = '200';
    slider.step = '5';
    slider.value = String(currentVol);
    slider.className = 'studio-range member-vol-slider';
    slider.dataset.ctl = 'member:' + memberId + ':volume';
    muteBtn.dataset.ctl = 'member:' + memberId + ':mute';
    resetBtn.dataset.ctl = 'member:' + memberId + ':volume-reset';
    card.syncVolumeName = (label) => {
      slider.setAttribute('aria-label', 'Volume for ' + label);
      muteBtn.title = (slider.value === '0' ? 'Unmute ' : 'Mute ') + label;
      muteBtn.setAttribute('aria-label', muteBtn.title);
    };
    const syncVolUi = (pct) => {
      slider.value = String(pct);
      syncRangeFill(slider);
      volLabel.textContent = pct === 0 ? 'User volume · Muted' : 'User volume · ' + pct + '%';
      muteFace.replaceChildren(svgUse(pct === 0 ? 'volx' : 'vol'));
      muteFace.classList.toggle('is-danger', pct === 0);
      card.syncVolumeName(memberMenuName(memberId) || name);
      resetBtn.hidden = pct === 100;
    };
    syncVolUi(currentVol);

    slider.oninput = () => {
      const pct = Number(slider.value);
      media.setUserVolume(memberId, pct);
      syncVolUi(pct);
    };
    muteBtn.onclick = () => {
      syncVolUi(media.toggleUserMute(memberId));
    };
    resetBtn.onclick = () => {
      media.setUserVolume(memberId, 100);
      syncVolUi(100);
      slider.focus({ preventScroll: true });
    };

    volControls.append(resetBtn, muteBtn);
    volHead.append(volLabel, volControls);
    volSection.append(volHead, slider);
    card.replaceChildren(details, volSection, memberCardActions(card, memberId));
  } else if (isSelf) {
    const actions = element('div', '', 'member-card-actions');
    const edit = element('button', 'Edit profile', 'chrome-btn');
    edit.type = 'button';
    edit.dataset.ctl = 'member:' + memberId + ':edit-profile';
    edit.setAttribute('aria-haspopup', 'dialog');
    edit.setAttribute('aria-expanded', 'false');
    // A navigation away: the card closes and its row stops announcing it;
    // Settings is not the row's popup (it comes back to the row, quietly).
    edit.onclick = () => {
      const from = surfaceOpener(card);
      try { card.hidePopover(); } catch {}
      const dlg = $('settings-editor');
      if (!dlg.open) { dlg.surfaceSource = from; dlg.surfaceQuiet = true; }
      settings.open('profile');
    };
    actions.append(edit);
    card.replaceChildren(details, actions);
  } else card.replaceChildren(details);

  card.dataset.memberId = String(memberId);
  card.syncActions?.(name, voiceInfo);
  try {
    if (card.matches(':popover-open')) card.hidePopover();
  } catch {}
  surfaceOpened(card, anchor);
  showFrom(card, anchor);
  // Where it opens from: the click, else beside its anchor.
  const rect = anchor?.getBoundingClientRect?.();
  card.spot = { x: event?.clientX || null, y: event?.clientY || null, rect: rect ? { left: rect.left, right: rect.right, top: rect.top } : null, anchor: anchor ?? null };
  placeMemberCard(card);
  // Focus goes into it (Tab stays inside; Esc goes back to its opener).
  focusIntoSurface(card);
}
// The member card at its spot, kept inside the viewport at its size now (on
// open, and after every refresh that redraws it).
function placeMemberCard(card) {
  if (!card.matches(':popover-open') || !card.spot) return;
  const { x, y, rect } = card.spot;
  const view = visibleView(), edge = cssPx('--pop-edge', 8);
  const top = view.top + edge + (document.body.dataset.chrome === 'custom' ? cssPx('--titlebar-h', 36) : 0);
  const bottom = view.top + view.height - edge;
  card.style.maxHeight = Math.max(0, bottom - top) + 'px';
  card.style.maxWidth = Math.max(0, view.width - 2 * edge) + 'px';
  const width = card.offsetWidth;
  // Use the fractional layout height, independent of the opening animation.
  const height = parseFloat(getComputedStyle(card).height);
  let left = x ? x + 10 : rect ? rect.left - width - 10 : 20;
  const top0 = y ? y - 12 : rect ? rect.top : 60;
  if (rect && !x && left < 10) left = rect.right + 10;
  card.style.left = Math.max(view.left + edge, Math.min(view.left + view.width - width - edge, left)) + 'px';
  card.spot.bottom ??= Math.min(bottom, Math.max(top, top0) + height);
  const desired = document.body.dataset.layout === 'phone' ? top0 : card.spot.bottom - height;
  card.style.top = Math.max(top, Math.min(bottom - height, desired)) + 'px';
}

function drawVoiceTransfer() {
  renderUpdate();
  const bar = $('voice-transfer');
  if (!bar) return;
  const room = remoteVoice && media?.rooms.get(remoteVoice.channel_id);
  bar.hidden = !room || room.unavailable || !!media.call || !!media.pendingMove || sessionLocked || !navigator.onLine;
  if (bar.hidden) return;
  const name = $('voice-transfer-room');
  if (name.textContent !== room.name) name.textContent = room.name;
  const button = $('takeover-btn');
  button.title = remoteVoice.mode === 'listen' ? 'Switch here as a listener'
    : remoteVoice.mode === 'muted' || media.premuted ? 'Switch here with your microphone muted'
    : 'Switch here with your microphone';
  button.setAttribute('aria-label', button.title + ' in ' + room.name);
}

$('takeover-btn')?.addEventListener('click', () => {
  const remote = remoteVoice;
  if (!remote || !media || media.call || sessionLocked || !navigator.onLine) return;
  media.confirmJoin(remote.channel_id, remote.mode === 'listen' ? 'listen' : 'mic', remote);
});

function voiceMode(call) {
  return call.listening ? 'listen' : call.muted || media.deafened ? 'muted' : 'mic';
}

async function openDirectMessage(memberId) {
  const current = store;
  if (!current) return;
  try {
    const dm = await current.host('account', { op: 'open_dm', member_id: memberId });
    if (store !== current) return;
    await refresh();
    const target = dmList.find((d) => d.channel_id === dm.channel_id) || {
      channel_id: dm.channel_id,
      kind: 'text',
      name: dm.peer_name || members.get(memberId) || 'Direct Message',
      accessible: true,
      isDm: true,
      peer_id: memberId,
    };
    selectChannel(target);
    setDrawer();
  } catch (err) {
    handleError(err, current);
  }
}

// After a Leave (RoomMedia.left), until the host answers a heartbeat that
// says this page is out of that room, a presence reply can still list this
// member there: a reply asked for in that time does not put them back (the
// room drawn occupied again took the focus from its Join voice: states.mjs).
let leaveHeard = null;
const leaveFence = () => (media?.left && media.left !== leaveHeard ? media.left : null);
function sinceLeave(fence, room, presence) {
  if (fence?.channel !== room || media?.call?.channel === room || !presence) return presence;
  const me = settings.me.member_id, field = Array.isArray(presence.voice_members) ? 'voice_members' : 'members';
  return Array.isArray(presence[field]) && presence[field].includes(me) ? { ...presence, [field]: presence[field].filter((id) => id !== me) } : presence;
}
function refreshOnline(current, claim = null, force = false) {
  if (!current || current !== store || sessionLocked || !navigator.onLine || pageHidden) return;
  const previous = rosterRequest;
  if (!claim && !force && previous?.current === current && previous.call === media?.call) return previous.task;
  const request = { current, call: media?.call };
  rosterRequest = request;
  request.task = (async () => {
    try {
      await previous?.task;
      if (current !== store || sessionLocked || !navigator.onLine || pageHidden) return;
      if (claim && media.call !== claim.call) return;
      // Read the current lease *after* waiting. A refresh queued during a
      // switch must renew the new call, never send a pre-switch leave.
      // Never send an empty leave heartbeat while following a moderator move
      // (waiting for the destination room or reclaiming its voice slot).
      if (!claim && (media?.pendingMove || (media?.call?.followingMove && !media.call.voiceId))) return 'ok';
      const call = claim?.call ?? (media?.call?.voiceId ? media.call : null);
      const voice = call?.channel ?? null;
      const mode = call && (claim?.listening ? 'listen' : voiceMode(call));
      const update = call && {
        mode, connecting: !call.connected && !claim?.listening,
        ...(claim ? { transfer_from: call.transfer?.id } : { renew: call.voiceId }),
      };
      presenceClient ??= crypto.randomUUID();
      const left = media?.left;
      const res = await retryBusy(() => current.host('account', {
        op: 'online_members', client_id: presenceClient, voice_channel: voice, takeover: false, voice: update,
      }));
      if (current !== store || sessionLocked || !navigator.onLine || pageHidden) return;
      if (left && voice !== left.channel && !res.superseded && (leaveHeard?.n ?? 0) < left.n) leaveHeard = left;
      voiceStatusKnown = true;
      remoteVoice = res.voice_elsewhere ?? null;
      if (remoteVoice && media.interruptedCall) {
        media.interruptedCall = null;
        media.drawRejoinBar();
      }
      if (call && media.call === call) {
        if (res.superseded || !res.voice_id) {
          if (!claim && Number.isSafeInteger(res.voice_moved_to) && res.voice_moved_to !== call.channel) {
            permsStale = true;
            media.followMove(call.channel, res.voice_moved_to, { refreshBaseline: refreshPass });
          } else {
            const movedCall = call.followingMove ? call : null;
            media.endCall({ moved: true, suppressRoomChange: !!movedCall });
            if (claim && movedCall && !remoteVoice) {
              media.recordMoveFailure?.(movedCall, 'Your voice connection couldn’t be claimed. Try again.', { canRetry: true });
            } else {
              status(remoteVoice ? 'Voice is on another device.' : 'This call has ended.');
            }
          }
        } else {
          call.voiceId = res.voice_id;
          call.voiceMode = mode;
        }
      }
      drawVoiceTransfer();
      if (rosterRequest === request) {
        const online = res.members || [];
        lastOnlineMembers = online;
        refreshMemberCard();
        drawOnlineMembers(online);
        syncWorkspaceChrome();
      }
      return 'ok';
    } catch (error) {
      if (rosterRequest !== request) return;
      remoteVoice = null;
      voiceStatusKnown = false;
      drawVoiceTransfer();
      // Keep the last roster the host gave rather than blanking the pane.
      if (!lastOnlineMembers.length) drawOnlineMembers([], 'Online members unavailable.');
      handleError(error, current);
      // The refresh that waited on this roster was only partial.
      return 'partial';
    } finally {
      if (rosterRequest === request) rosterRequest = null;
    }
  })();
  return request.task;
}

let replyWatch = null;
function setReply(msg) {
  if (msg && sessionLocked) return;
  replyWatch?.();
  replyWatch = null;
  replyingTo = msg ? {
    channel: channel?.channel_id,
    seq: msg.seq,
    author: members.get(msg.author_id) || (msg.author_id === settings?.me?.member_id ? myName() : 'Former member'),
    preview: replyPreview(msg),
  } : null;
  // The excerpt follows the original (an edit, a spoiler, a delete); the
  // target, the draft and focus stay as they are.
  if (msg && channel) {
    replyWatch = onMessageContent(contentId(channel.channel_id, msg), (next) => {
      if (!replyingTo) return;
      replyingTo.preview = replyPreview(next);
      drawReplyBar();
    });
  }
  drawReplyBar();
  if (replyingTo) $('message')?.focus();
}
function drawReplyBar() {
  const bar = $('reply-bar');
  if (!bar) return;
  if (!replyingTo) {
    bar.hidden = true;
    $('reply-bar-text').replaceChildren();
    return;
  }
  const author = element('span', 'Replying to ', 'reply-bar-author');
  author.append(element('b', replyingTo.author));
  $('reply-bar-text').replaceChildren(author, element('span', ' ' + replyingTo.preview, 'reply-bar-preview'));
  bar.hidden = false;
}
$('reply-cancel')?.addEventListener('click', () => { setReply(null); $('message').focus(); });

// "Rik is typing…" with the three dots (mockup `typing`). The line keeps its
// height when empty so the composer does not jump.
// A typing event says only "typing now" (the host sends one at most every
// 3 s while someone types): each lasts TYPING_TTL_MS from its arrival on
// this page's clock. A sweep runs while any is held, so the line
// clears on time on every page, also after a sleep or a throttled timer
// (visibility, focus and pageshow sweep too).
const TYPING_TTL_MS = 7000;
const TYPING_MAX_TTL_MS = 30000;
let typingSweep = 0;
function sweepTyping() {
  const nowMs = Date.now();
  for (const [c, map] of typingByChannel) {
    for (const [id, until] of map) if (until <= nowMs || until > nowMs + TYPING_MAX_TTL_MS) map.delete(id);
    if (!map.size) typingByChannel.delete(c);
  }
  if (!typingByChannel.size && typingSweep) { clearInterval(typingSweep); typingSweep = 0; }
  else if (typingByChannel.size && !typingSweep) typingSweep = setInterval(() => renderTypingBar(), 1000);
}
for (const [target, type] of [[document, 'visibilitychange'], [window, 'focus'], [window, 'pageshow'], [document, 'resume']]) {
  target.addEventListener(type, () => renderTypingBar());
}
function renderTypingBar() {
  const bar = $('typing-bar');
  if (!bar) return;
  sweepTyping();
  const text = $('typing-text');
  const names = [];
  if (channelSupportsChat(channel) && !(channel.kind === 'voice' && !voiceChatOpen)) {
    const map = typingByChannel.get(channel.channel_id);
    const nowMs = Date.now();
    if (map) {
      for (const [id, until] of map) {
        if (until <= nowMs) { map.delete(id); continue; }
        if (id !== settings?.me?.member_id) names.push(members.get(id) || 'Someone');
      }
    }
  }
  bar.classList.toggle('is-active', names.length > 0);
  stepTypingDots();
  // The line is a live region: touch it only when what it says changes.
  const said = JSON.stringify(names);
  if (bar.said === said) return;
  bar.said = said;
  const b = (n) => element('b', n);
  const t = (s) => document.createTextNode(s);
  if (!names.length) text.replaceChildren();
  else if (names.length === 1) text.replaceChildren(b(names[0]), t(' is typing…'));
  else if (names.length === 2) text.replaceChildren(b(names[0]), t(' and '), b(names[1]), t(' are typing…'));
  else text.replaceChildren(b(names[0]), t(', '), b(names[1]), t(' and ' + (names.length - 2) + ' more are typing…'));
}

// The dots step a few times a second, only while the line shows and the page
// is visible (rc.3 F-19; live.css has why).
let typingDotsTimer = 0;
function stepTypingDots() {
  const bar = $('typing-bar');
  const dots = bar?.querySelector('.dots3');
  const run = !!dots && bar.classList.contains('is-active') && !document.hidden
    && document.documentElement.dataset.motion !== 'off' && !matchMedia('(prefers-reduced-motion: reduce)').matches;
  if (run && !typingDotsTimer) {
    dots.dataset.beat = '0';
    typingDotsTimer = setInterval(() => { dots.dataset.beat = String(((Number(dots.dataset.beat) || 0) + 1) % 3); }, 400);
  } else if (!run && typingDotsTimer) {
    clearInterval(typingDotsTimer);
    typingDotsTimer = 0;
  }
}
document.addEventListener('visibilitychange', stepTypingDots);

// ------------------------------------------------------------ anchored surfaces
// One owner for what opened every popover and dialog in the page: a capture
// listener on the document sees each one open and close (`beforetoggle`),
// also those other modules open. Code that knows the opener says so first
// (`surfaceOpened`, or `box.surfaceSource` from another module); otherwise it
// is what had focus. The manager does three things, nothing more:
// - The opener, by its control key: every trigger carries `data-ctl`, a key
//   that stays the same when it is drawn again (`msg:<cid>:more`,
//   `member:<id>:row`, `join:<roomId>`), and is found again by that key
//   wherever it is drawn now (for a message's control, in that message's
//   row); the element itself is only a hint. A surface does not open for a
//   message that has gone, and closes when it goes.
// - `aria-expanded`: on the opener as drawn now while it is open (set again
//   after every feed patch), cleared on close.
// - Focus: into the surface on open (a menu's first item, else the surface).
//   On close, if focus was lost (left in the surface, on the page body, or
//   detached), it goes by one order (`focusOrder`): the opener by its key;
//   for a message's control, the row's More, its ⋯, its editor, the row, and
//   if the row is gone, the next row, else the previous; then the composer
//   if it can be used, else the page's visible primary action ("Sign in
//   again", "Switch here"), else the main region. Never the page body.
// Tab is the browser's: a modal dialog makes the rest of the page inert,
// and a non-modal popover, shown from its trigger, closes when Tab takes
// focus out of it (light dismiss), focus going on where Tab took it. Native
// controls keep their own keys.
// A surface removed with what holds it goes through `removeSurface`
// (extras.mjs), which closes it first; an entry whose surface left the page
// anyway is pruned at the next open, close or feed patch.
const surfaceOpeners = new Map();
const feedRows = (list = $('feed')) => [...list.children].filter((n) => n.matches('.post[data-key]'));
// A message's row: in the feed, or a reply in the open thread's pane (work
// package 6; a root and its replies never share a list).
function feedRowFor(cid) {
  return cid ? [...$('feed').children, ...$('thread-list').children].find((n) => n.dataset.cid === cid) ?? null : null;
}
const rowByKey = (key, list = $('feed')) => (key ? feedRows(list).find((n) => n.dataset.key === key) ?? null : null);
// The rows next to `row` (by key) in `list`, for when it goes.
function nearRows(row, list = $('feed')) {
  const rows = feedRows(list), at = rows.indexOf(row);
  return at < 0 ? null : { next: rows.slice(at + 1).map((n) => n.dataset.key), prev: rows.slice(0, at).reverse().map((n) => n.dataset.key) };
}
// The control with key `key` drawn now (in `within`, if given): the hint if
// it still is one, else one that is shown, else the first.
function byCtl(key, hint = null, within = document) {
  if (!key || !within) return null;
  const all = [...within.querySelectorAll('[data-ctl="' + CSS.escape(key) + '"]')];
  if (hint && all.includes(hint)) return hint;
  return all.find((x) => x.checkVisibility?.()) ?? all[0] ?? null;
}
function describeOpener(el) {
  if (!el?.tagName || el === document.body) return { ctl: null, cid: null, hint: null, near: null };
  const row = el.closest('#feed > [data-cid]');
  return { ctl: el.dataset.ctl ?? null, cid: row?.dataset.cid ?? null, hint: el, near: row ? nearRows(row) : null };
}
function resolveOpener(o) {
  if (!o) return null;
  if (!o.ctl) return o.hint?.isConnected ? o.hint : null;
  // A message's control is looked for in that message's row only.
  return byCtl(o.ctl, o.hint, o.cid ? feedRowFor(o.cid) : document);
}
// A control that opens a surface says whether it is open: "true" only for
// the kind of popup it announces (a voice room's row announces its context
// menu, not the call's setup dialog; a menu's trigger, not a dialog one of
// its items opened).
// A handoff (`handoff`: a menu's item opened another surface for the same
// trigger, More › Add reaction) is the exception: the trigger, shared,
// announces what it handed over to, and controls it (below).
const popupKind = (box) => (box?.getAttribute('role') === 'menu' ? 'menu' : 'dialog');
function setExpanded(el, on, box = null, handoff = false) {
  if (!el?.hasAttribute?.('aria-haspopup') && !el?.hasAttribute?.('aria-expanded')) return;
  const says = el.getAttribute('aria-haspopup');
  if (on && box && says && !handoff && (says === 'true' ? 'menu' : says) !== popupKind(box)) return;
  el.setAttribute('aria-expanded', String(on));
  // A handoff to another surface anchored to the same trigger (More →
  // Notification settings, More › Add reaction): the trigger controls that
  // one while it is open, and announces its kind (a menu, a dialog); its own
  // again once it has closed.
  if (on && box?.id && el.hasAttribute('aria-controls') && el.getAttribute('aria-controls') !== box.id) {
    el.dataset.controlsOwn ??= el.getAttribute('aria-controls');
    el.setAttribute('aria-controls', box.id);
  } else if (!on && el.dataset.controlsOwn != null) {
    el.setAttribute('aria-controls', el.dataset.controlsOwn);
    delete el.dataset.controlsOwn;
  }
  if (on && box && handoff && says && (says === 'true' ? 'menu' : says) !== popupKind(box)) {
    el.dataset.popupOwn ??= says;
    el.setAttribute('aria-haspopup', popupKind(box));
  } else if (!on && el.dataset.popupOwn != null) {
    el.setAttribute('aria-haspopup', el.dataset.popupOwn);
    delete el.dataset.popupOwn;
  }
}
// `quiet`: a navigation away from the opener (Edit profile opens Settings):
// focus comes back to it, but it does not announce the surface.
// A menu item's action runs with `handingOff` set to the menu's trigger: a
// surface it opens for that trigger is a handoff (setExpanded).
let handingOff = null;
function surfaceOpened(box, el, quiet = false) {
  const was = surfaceOpeners.get(box);
  if (was) { setExpanded(was.el, false); setExpanded(resolveOpener(was), false); }
  const o = { ...describeOpener(el), quiet, handoff: !!el && el === handingOff, el: null, anchor: null };
  surfaceOpeners.set(box, o);
  reanchor(box, o);
}
function surfaceOpener(box) {
  return resolveOpener(surfaceOpeners.get(box));
}
// The palette and the shortcut sheet (palette.mjs returnTarget) take focus
// back to the control a popover was opened from: this manager's word.
if (window.NoiseShell) window.NoiseShell.serverDestination = serverDestination;
if (window.NoiseShell) window.NoiseShell.surfaceOpener = (box) => (surfaceOpeners.has(box) ? surfaceOpener(box) : null);
// The opener as drawn now announces the open surface and is its anchor; the
// one drawn before it (replaced by a redraw) no longer announces anything,
// and the surface hears of the new one (`noise:reanchor`, to place itself
// by it). For every surface, submenus included (they are the same box).
// A popover shown from its trigger is shown again from the one drawn now
// (`reshowFrom`), so the browser's Tab order goes from the trigger as drawn
// now into it and past its end on to what follows that trigger.
function reanchor(box, o) {
  const el = resolveOpener(o);
  if (o.el && o.el !== el) setExpanded(o.el, false);
  o.el = el;
  if (!el) return;
  if (!o.quiet) setExpanded(el, true, box, o.handoff);
  const moved = !!o.anchor && o.anchor !== el;
  o.anchor = o.hint = el;
  if (!moved) return;
  if (box.shownFrom && box.shownFrom !== el && surfaceIsOpen(box)) reshowFrom(box, el);
  box.dispatchEvent(new CustomEvent('noise:reanchor', { detail: { anchor: el } }));
}
// Hidden and shown again in the same task (nothing is painted between):
// the surface's own listeners and the manager do not see it close or open
// (`reshowing`: the document's capture listener stops the events), and
// focus stays on the control it was on inside it. Its opening transition
// does not run again: a menu left open over a list that redraws (the voice
// rooms' rows on every speaking or presence change) would otherwise fade
// out and back in each time (owner feedback rc.8).
let reshowing = 0;
function reshowFrom(box, el) {
  const at = document.activeElement, inside = box.contains(at), scroll = box.scrollTop;
  reshowing++;
  box.style.transition = 'none';
  try {
    box.hidePopover();
    box.showPopover({ source: el });
    box.shownFrom = el;
  } catch {} finally {
    reshowing--;
    // Its open style is applied (with no transition) before the inline
    // rule goes, so @starting-style has nothing to animate from.
    void getComputedStyle(box).opacity;
    box.style.transition = '';
  }
  box.scrollTop = scroll;
  if (inside && at.isConnected && document.activeElement !== at) at.focus({ preventScroll: true });
}
// After a redraw (the feed, the channel list, the member list): the open
// surfaces' openers as drawn now (and the rows next to them).
function syncSurfaceOpeners() {
  pruneSurfaces();
  for (const [box, o] of surfaceOpeners) {
    reanchor(box, o);
    const row = feedRowFor(o.cid);
    if (row) o.near = nearRows(row) ?? o.near;
  }
}
const hideSurface = (box) => { try { if (box.tagName === 'DIALOG') box.close(); else box.hidePopover(); } catch {} };
// A popover shown from its trigger (\`source\`): the browser's Tab goes from
// the trigger into it, and past its end on to what follows the trigger.
// One helper for every popover in the page (shell.js's server menu and a
// call's voice controls too): it records the trigger shown from, so the
// manager shows it again from the trigger as drawn now (reanchor).
const showFrom = (pop, from) => window.NoiseShell.showFrom(pop, from);
const surfaceIsOpen = (b) => (b.tagName === 'DIALOG' ? b.open : b.matches(':popover-open'));
// A surface opened from a message closes when the message goes.
function closeOrphanSurfaces() {
  for (const [box, o] of [...surfaceOpeners]) if (o.cid && !currentMessage(o.cid)) hideSurface(box);
  const asked = $('delete-dialog');
  if (asked.open && (asked.channel !== channel?.channel_id || !currentMessage(asked.cid))) asked.close();
}
const lostFocus = (box) => {
  const now = document.activeElement;
  return !now || now === document.body || !now.isConnected || !!box?.contains(now);
};
// Hand an entry's opener its closed state, and focus on if it was lost.
// A modal dialog keeps the rest of the page inert until it has closed:
// focus goes on once it has (its \`close\` event), meanwhile nothing else
// moves it (\`rescueFocus\` waits).
let focusPending = 0;
function settleOpener(box, o) {
  const el = resolveOpener(o);
  setExpanded(el, false);
  if (o.el && o.el !== el) setExpanded(o.el, false);
  if (o.hint && o.hint !== el) setExpanded(o.hint, false);
  if (box.tagName === 'DIALOG' && box.matches(':modal')) {
    focusPending++;
    let done = false;
    const after = () => {
      if (done) return;
      done = true;
      focusPending--;
      if (lostFocus(box)) focusFirst(focusOrder(o, resolveOpener(o)));
    };
    box.addEventListener('close', after, { once: true });
    setTimeout(after, 500);
    return;
  }
  if (lostFocus(box)) focusFirst(focusOrder(o, el));
}
// The close path of every surface (synchronous).
function surfaceClosed(box) {
  const o = surfaceOpeners.get(box);
  if (!o) return;
  surfaceOpeners.delete(box);
  settleOpener(box, o);
}
// The safety net: a surface that left the page without closing (removed
// with what held it) is closed here.
function pruneSurfaces() {
  for (const [box, o] of [...surfaceOpeners]) {
    if (box.isConnected) continue;
    surfaceOpeners.delete(box);
    settleOpener(box, o);
  }
}
// Where focus goes in a row when the control it was on is not there: More,
// the touch ⋯, the editor, the row (a quick reaction is never a stand-in).
const rowFallbacks = (row) => [row.querySelector(':scope > .hovbar [data-ctl$=":more"]'), row.querySelector(':scope > .post-more'),
  row.querySelector('.inline-edit-form textarea'), row];
// A control that can take focus: drawn, enabled, not in an inert part.
const usable = (el) => !!el?.isConnected && !el.disabled && !el.closest('[inert]') && el.checkVisibility?.() !== false;
// The main region, focusable for as long as it holds focus.
function mainRegion() {
  const main = [...document.querySelectorAll('main')].find((m) => m.checkVisibility?.());
  if (!main) return null;
  if (!main.hasAttribute('tabindex')) {
    main.tabIndex = -1;
    main.addEventListener('blur', () => main.removeAttribute('tabindex'), { once: true });
  }
  return main;
}
// The end of every order: the composer if it can be used, else the page's
// visible primary action, else the main region.
const focusTail = () => [() => (usable($('message')) ? $('message') : null),
  () => [...document.querySelectorAll('[data-primary-action]')].find(usable) ?? null, mainRegion];
// The first of `tries` (an element, or a function giving one when reached)
// that takes focus (a row's toolbar shows on hover or focus only: shown
// while focus goes to it).
function focusFirst(tries) {
  for (let t of tries) {
    if (typeof t === 'function') t = t();
    if (!t?.isConnected || t === document.body) continue;
    const row = t.closest?.('#feed > [data-key]');
    if (row) row.dataset.returning = '';
    try { t.focus({ preventScroll: true }); } finally { if (row) delete row.dataset.returning; }
    if (document.activeElement === t) return true;
  }
  return false;
}
// The explicit order focus goes back by (see above).
function focusOrder(o, el) {
  const row = el?.closest?.('#feed > [data-key]') ?? feedRowFor(o?.cid);
  if (row) return [el, ...rowFallbacks(row), ...focusTail()];
  const near = (o?.cid && o.near) || { next: [], prev: [] };
  const next = near.next.map((k) => rowByKey(k)).find(Boolean), prev = near.prev.map((k) => rowByKey(k)).find(Boolean);
  return [el, next, prev, ...focusTail()];
}
// Focus that went with what was removed (on the page body now) goes on by
// the same order's end.
let lastFocused = null;
document.addEventListener('focusin', (e) => { lastFocused = e.target; }, true);
// The control it was on, drawn again (by its key), else the order's end.
function rescueFocus() {
  const now = document.activeElement;
  if (focusPending || (now && now !== document.body && now.isConnected)) return;
  if (!lastFocused || lastFocused.isConnected) return;
  const key = lastFocused.dataset?.ctl;
  focusFirst([key ? byCtl(key) : null, ...focusTail()]);
}
// Wherever a redraw took it (the channel list, the member list, a card);
// open surfaces follow their openers there.
new MutationObserver(() => {
  rescueFocus();
  // Fallen back to the main region, a primary action drawn since takes it.
  if (document.activeElement?.matches?.('main[tabindex="-1"]')) offerPrimary();
  if (surfaceOpeners.size) syncSurfaceOpeners();
}).observe(document.body, { childList: true, subtree: true });
// A primary action shown once focus has fallen back (to the main region, or
// to the page body with what it was on removed) takes it: "Sign in again"
// when a lock's banner shows after the feed went.
function offerPrimary() {
  const now = document.activeElement;
  const fell = !!now?.matches?.('main[tabindex="-1"]') || ((!now || now === document.body) && !!lastFocused && !lastFocused.isConnected);
  if (fell) focusFirst(focusTail());
}
// A surface's own Tab order, and where focus starts in it.
const FOCUS_IN = 'button, a[href], textarea, input, select, [tabindex]';
const tabbable = (box) => [...box.querySelectorAll(FOCUS_IN)].filter((x) => x.tabIndex >= 0 && !x.disabled && x.checkVisibility?.());
function focusIntoSurface(box) {
  if (!box.isConnected || box.hasAttribute('data-keep-trigger-focus') || box.contains(document.activeElement)) return;
  const first = box.getAttribute('role') === 'menu' ? tabbable(box)[0] : null;
  if (first) { first.focus({ preventScroll: true }); return; }
  if (!box.hasAttribute('tabindex')) box.tabIndex = -1;
  box.focus({ preventScroll: true });
}
const isSurface = (box) => box instanceof HTMLElement && (box.tagName === 'DIALOG' || box.hasAttribute('popover'));
document.addEventListener('beforetoggle', (e) => {
  const box = e.target;
  if (!isSurface(box)) return;
  if (reshowing) { e.stopImmediatePropagation(); return; }
  pruneSurfaces();
  if (e.newState === 'closed') { box.shownFrom = null; surfaceClosed(box); return; }
  const source = box.surfaceSource, quiet = !!box.surfaceQuiet;
  box.surfaceSource = null;
  box.surfaceQuiet = false;
  if (source || !surfaceOpeners.has(box)) surfaceOpened(box, source ?? document.activeElement, quiet);
  const o = surfaceOpeners.get(box);
  // Not for a message that has gone (its row may still be drawn).
  if (o.cid && !currentMessage(o.cid)) {
    e.preventDefault();
    surfaceOpeners.delete(box);
    setExpanded(o.el, false);
    setExpanded(resolveOpener(o), false);
  }
}, true);
document.addEventListener('toggle', (e) => {
  const box = e.target;
  if (!isSurface(box)) return;
  // The coalesced event of a reshow (closed and open again at once).
  // Only when it is open now: an open and a close in one go also coalesce
  // (closed>closed), and the box's own listeners must hear that it closed.
  if (e.oldState === e.newState && surfaceIsOpen(box)) { e.stopImmediatePropagation(); return; }
  if (e.newState !== 'open' || !surfaceOpeners.has(box)) return;
  if (surfaceIsOpen(box)) focusIntoSurface(box);
}, true);
// Light dismiss by Tab: a non-modal popover closes once Tab has taken focus
// outside it (past its end, or Shift Tab before its start), focus staying
// where it went, also out of the page's Tab order (no related target: the
// next frame says where focus is). A click elsewhere is the browser's own
// light dismiss; focus moved by code leaves it open. Focus into a surface
// opened from inside it keeps it open.
const holdsFocus = (box, el) => !!el && (box.contains(el) ||
  [...surfaceOpeners].some(([b, o]) => b !== box && b.contains(el) && !!o.hint && box.contains(o.hint)));
let tabbing = false;
document.addEventListener('keydown', (e) => {
  if (e.key !== 'Tab') return;
  tabbing = true;
  setTimeout(() => { tabbing = false; });
}, true);
document.addEventListener('focusout', (e) => {
  if (!tabbing) return;
  for (const box of surfaceOpeners.keys()) {
    if (!box.hasAttribute('popover') || !box.contains(e.target) || holdsFocus(box, e.relatedTarget)) continue;
    requestAnimationFrame(() => {
      if (surfaceIsOpen(box) && !holdsFocus(box, document.activeElement)) hideSurface(box);
    });
  }
}, true);
// Every control that opens a surface starts closed.
for (const el of document.querySelectorAll('[aria-haspopup]:not([aria-expanded])')) el.setAttribute('aria-expanded', 'false');

// The open member card shows the member as the directory and presence say
// now (a rename, a role, going online), whatever row or list opened it.
function refreshMemberCard() {
  const card = $('member-card');
  if (card?.matches(':popover-open') && card.dataset.memberId) openMemberCard(Number(card.dataset.memberId), null, null, { refresh: true });
}

// The pickers (emoji, GIF, soundboard) open above their button, inside the
// visible part of the page: the visual viewport (zoomed in, the part on
// screen), 8 px in from its edges, and no wider or taller than it less
// 16 px (--pop-view-w / --pop-view-h; the panel scrolls inside). An open one
// is placed again whenever the window or the visual viewport resizes or
// scrolls, the phone turns or the layout changes, so it never stays where
// the old view put it (off screen after a turn or a zoom); its button gone,
// hidden or out of view, it is kept inside the view where it is.
const placedPopovers = new Map(); // open picker -> its button
const POP_INSET = 8;
// A picker that changes size while open (results arriving, a search
// narrowing them) is placed again at its new size, so it never runs off the
// view (owner feedback 1: the GIF picker filled in below the window).
const popoverSizes = typeof ResizeObserver === 'function' ? new ResizeObserver((entries) => {
  for (const e of entries) {
    const pop = e.target;
    if (placedPopovers.has(pop) && pop.matches(':popover-open')) placePopover(pop, placedPopovers.get(pop));
  }
}) : null;
// Auto popovers may light-dismiss on pointerup before the opener's click.
// Remember only this gesture, and keep keyboard clicks independent.
let pressedPicker = null;
document.addEventListener('pointerdown', e => {
  pressedPicker = null;
  if (e.button !== 0) return;
  for (const [pop, anchor] of placedPopovers) {
    if (anchor?.contains?.(e.target) && pop.matches(':popover-open')) {
      pressedPicker = { pop, anchor, pointerId: e.pointerId };
      break;
    }
  }
}, true);
document.addEventListener('pointercancel', () => { pressedPicker = null; }, true);
document.addEventListener('click', e => {
  const prior = pressedPicker;
  pressedPicker = null;
  const anchor = e.target.closest?.('#emoji-btn,#gif-btn,#thread-emoji,#thread-gif');
  if (!anchor) return;
  const pop = $(anchor.id.includes('emoji') ? 'emoji-popover' : 'gif-popover');
  const wasOpen = e.detail && prior?.anchor === anchor && prior.pop === pop &&
    (e.pointerId == null || prior.pointerId === e.pointerId);
  if (!wasOpen && !(placedPopovers.get(pop) === anchor && pop.matches(':popover-open'))) return;
  e.stopPropagation();
  e.preventDefault();
  hideSurface(pop);
  anchor.focus({ preventScroll: true });
}, true);
function positionPopover(pop, anchor) {
  try { if (pop.matches(':popover-open')) pop.hidePopover(); } catch {}
  surfaceOpened(pop, anchor);
  showFrom(pop, anchor);
  placedPopovers.set(pop, anchor);
  placePopover(pop, anchor);
  popoverSizes?.observe(pop);
  focusIntoSurface(pop);
}
// A picker opened from the thread pane stays over the pane (owner feedback
// rc.4): its sideways room is the pane's, at least PANE_PICKER_MIN wide
// (a narrower pane lends it room to its left), inside the visible view.
const PANE_PICKER_MIN = 300;
function pickerView(anchor) {
  const view = visibleView();
  const pane = anchor?.isConnected ? anchor.closest?.('.threadpane') : null;
  if (!pane || currentLayout() === 'phone') return view;
  const r = pane.getBoundingClientRect();
  if (!r.width) return view;
  const right = Math.min(view.left + view.width, r.right);
  const left = Math.max(view.left, Math.min(r.left, right - PANE_PICKER_MIN));
  return { left, top: view.top, width: right - left, height: view.height };
}
function placePopover(pop, anchor) {
  const view = pickerView(anchor);
  pop.style.setProperty('--pop-view-w', Math.max(0, Math.floor(view.width - 2 * POP_INSET)) + 'px');
  pop.style.setProperty('--pop-view-h', Math.max(0, Math.floor(view.height - 2 * POP_INSET)) + 'px');
  const w = pop.offsetWidth || 320;
  const h = pop.offsetHeight || 340;
  const minLeft = view.left + POP_INSET, maxLeft = view.left + view.width - w - POP_INSET;
  const minTop = view.top + POP_INSET, maxTop = view.top + view.height - h - POP_INSET;
  const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
  const shown = anchor?.isConnected && anchor.checkVisibility?.();
  let r = shown ? anchor.getBoundingClientRect() : null;
  if (r && (r.right < view.left || r.left > view.left + view.width || r.bottom < view.top || r.top > view.top + view.height)) r = null;
  if (!r && anchor && pop.style.left) {
    pop.style.left = clamp(parseFloat(pop.style.left) || 0, minLeft, maxLeft) + 'px';
    pop.style.top = clamp(parseFloat(pop.style.top) || 0, minTop, maxTop) + 'px';
    return;
  }
  // A composer's picker sits above the whole composer card, so the text
  // being written stays in view.
  const card = r && anchor.closest?.('.comp, .thread-comp');
  if (card) {
    const c = card.getBoundingClientRect();
    r = { left: r.left, right: r.right, top: c.top, bottom: c.bottom };
  }
  let left = r ? r.left : view.left + 24;
  let top = r ? r.top - h - 8 : view.top + 100;
  // Above its button; below it only when that fits and above does not.
  if (top < minTop && r && r.bottom + 8 + h <= view.top + view.height - POP_INSET) top = r.bottom + 8;
  pop.style.left = clamp(left, minLeft, maxLeft) + 'px';
  pop.style.top = clamp(top, minTop, maxTop) + 'px';
}
let replacingPopovers = 0;
function replacePopovers() {
  if (replacingPopovers || !placedPopovers.size) return;
  // Once the page has laid out at the new size.
  replacingPopovers = requestAnimationFrame(() => {
    replacingPopovers = 0;
    for (const [pop, anchor] of placedPopovers) {
      if (pop.matches(':popover-open')) placePopover(pop, anchor);
      else placedPopovers.delete(pop);
    }
  });
}
window.addEventListener('resize', replacePopovers);
window.visualViewport?.addEventListener('resize', replacePopovers);
window.visualViewport?.addEventListener('scroll', replacePopovers);
window.addEventListener('noise:layout', replacePopovers);
screen.orientation?.addEventListener?.('change', replacePopovers);
// Owner feedback rc.4: an open picker or menu follows its button when the
// layout moves it without the window changing size: the room chat or thread
// pane dragged wider, the members pane shown or hidden, the channel list
// folded, a drawer opening. Any change in the size of the panes around it
// places every open anchored surface again (once per frame).
let relayoutQueued = 0;
function relayoutSurfaces() {
  if (relayoutQueued) return;
  relayoutQueued = requestAnimationFrame(() => {
    relayoutQueued = 0;
    replacePopovers();
    const notify = $('notify-menu');
    if (notify.matches(':popover-open') && !notify.at) placeNotifyMenu();
    for (const id of ['threads-menu', 'pins-menu']) if ($(id)) placeListMenu($(id));
    for (const id of ['head-menu', 'message-menu']) {
      const menu = $(id);
      if (menu?.matches(':popover-open') && typeof menu.placeAgain === 'function') menu.placeAgain();
    }
    const card = $('member-card');
    if (card?.matches(':popover-open') && card.spot && !card.spot.x && card.spot.anchor?.isConnected && card.spot.anchor.checkVisibility?.()) {
      const r = card.spot.anchor.getBoundingClientRect();
      card.spot.rect = { left: r.left, right: r.right, top: r.top };
    }
    placeMemberCard(card);
  });
}
followViewport(relayoutSurfaces);
if (typeof ResizeObserver === 'function') {
  const panes = new ResizeObserver(relayoutSurfaces);
  for (const el of [$('navigation'), document.querySelector('.conversation'), $('channel-head'), $('stage-split'), $('room-media'), $('chat-panel'),
    $('feed-wrap'), $('compose-form'), $('people'), $('thread-pane'), $('thread-form')]) if (el) panes.observe(el);
}
for (const id of ['emoji-popover', 'gif-popover', 'soundboard-popover']) {
  $(id)?.addEventListener('toggle', (e) => { if (e.newState === 'closed') placedPopovers.delete(e.currentTarget); });
  $(id)?.addEventListener('noise:reanchor', (e) => {
    const pop = e.currentTarget;
    if (placedPopovers.has(pop) && e.detail?.anchor) placedPopovers.set(pop, e.detail.anchor);
  });
}

// A picker opened to react to a message (`target`: its content id) closes
// when that message goes, and a closed picker keeps no cells.
let emojiTargetWatch = null;
function clearEmojiTarget() {
  emojiTargetWatch?.();
  emojiTargetWatch = null;
  const pop = $('emoji-popover');
  if (pop) pop.target = null;
}
$('emoji-popover')?.addEventListener('beforetoggle', (e) => {
  if (e.newState !== 'closed') return;
  clearEmojiTarget();
  const pop = e.currentTarget;
  // After the hide has put focus back; a picker reopened at once keeps its cells.
  queueMicrotask(() => {
    if (pop.matches(':popover-open')) return;
    pop.replaceChildren();
    emojiFiller?.disconnect();
    emojiFiller = null;
  });
});
// Tab through a picker's grid keeps the focused cell in view.
for (const id of ['emoji-popover', 'gif-popover', 'soundboard-popover']) {
  $(id)?.addEventListener('focusin', (e) => { if (e.target !== e.currentTarget) e.target.scrollIntoView({ block: 'nearest' }); });
}
// The full Unicode emoji set (emoji-data.mjs, generated), loaded once: on
// the first idle moment after sign-in, else when a picker first opens.
let emojiData = null;
const loadEmojiData = () => (emojiData ??= import('./emoji-data.mjs').catch((e) => { emojiData = null; throw e; }));
const EMOJI_TONE_KEY = 'noise.emojiTone.v1';
const TONE_LABELS = ['Default', 'Light', 'Medium-light', 'Medium', 'Medium-dark', 'Dark'];
const TONE_SWATCH = ['✋', '✋🏻', '✋🏼', '✋🏽', '✋🏾', '✋🏿'];
function emojiTone() {
  try { const t = Number(localStorage.getItem(EMOJI_TONE_KEY)); return t >= 0 && t <= 5 ? t : 0; } catch { return 0; }
}
// The full set's group sections, built once per emoji set and kept across
// opens (rc.3 PERF-02). Every cell is in the DOM (its name, its `token`),
// in grids of six rows; a grid gets its glyphs once it comes near the
// picker's view (emojiFill), and one off screen is neither laid out nor
// painted (content-visibility, live.css .emoji-lazy). An open shapes the
// first screen of glyphs, not 1,914 (font fallback makes each costly), and
// a skin tone retints the toned cells in place. Clicks are handled by the
// picker's body.
let emojiSets = null;
const EMOJI_CHUNK = 48;
function emojiSections(data, skin) {
  if (emojiSets?.data !== data) emojiSets = { data, sections: null, skin: 0 };
  const glyph = (row) => (skin && row[4] ? row[4][skin - 1] : row[0]);
  if (!emojiSets.sections) {
    emojiSets.sections = data.EMOJI_GROUPS.map((name, g) => {
      const sec = element('div', '', 'picker-section');
      sec.dataset.group = String(g);
      sec.append(element('h4', name));
      const cells = [];
      for (const row of data.EMOJI) {
        if (row[3] !== g) continue;
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'emoji-cell';
        btn.token = glyph(row);
        btn.title = row[1];
        btn.setAttribute('aria-label', row[1]);
        if (row[4]) btn.toned = row;
        cells.push(btn);
      }
      sec.append(...emojiGrids(cells));
      return sec;
    });
    // The first screen at once.
    for (const grid of [...emojiSets.sections[0]?.querySelectorAll('.emoji-grid') ?? []].slice(0, 2)) emojiFill(grid);
    emojiSets.skin = skin;
  } else if (emojiSets.skin !== skin) {
    // Another tone: only the cells that have tones change, in place.
    for (const sec of emojiSets.sections) {
      for (const grid of sec.querySelectorAll('.emoji-grid')) {
        for (const btn of grid.children) {
          if (!btn.toned) continue;
          btn.token = glyph(btn.toned);
          if (grid.filled) btn.textContent = btn.token;
        }
      }
    }
    emojiSets.skin = skin;
  }
  return emojiSets.sections;
}
// Cells in grids of six rows, each laid out only near the view.
function emojiGrids(cells) {
  const grids = [];
  for (let i = 0; i < cells.length; i += EMOJI_CHUNK) {
    const grid = element('div', '', 'emoji-grid emoji-lazy');
    const part = cells.slice(i, i + EMOJI_CHUNK);
    grid.append(...part);
    // Its height until first laid out (eight a row, 35 px a row); its
    // width is the picker's (an intrinsic width would widen the grid).
    grid.style.containIntrinsicBlockSize = 'auto ' + (Math.ceil(part.length / 8) * 35 - 3) + 'px';
    grids.push(grid);
  }
  return grids;
}
function emojiFill(grid) {
  if (grid.filled) return;
  grid.filled = true;
  for (const btn of grid.children) btn.textContent = btn.token;
}
// The first screen's glyphs shaped while the page is idle, a grid at a
// time, in a copy out of view: the browser keeps their shapes, so the
// first open does not pay for font fallback (rc.3 PERF-02).
function emojiWarm(sections) {
  const grids = [...sections[0]?.querySelectorAll('.emoji-grid') ?? []].slice(0, 2);
  const idle = window.requestIdleCallback ?? setTimeout;
  const next = () => {
    const grid = grids.shift();
    if (!grid || emojiSets?.sections !== sections || document.getElementById('emoji-popover')?.matches(':popover-open')) return;
    emojiFill(grid);
    const copy = grid.cloneNode(true);
    copy.classList.remove('emoji-lazy');
    copy.style.cssText = 'position:fixed;left:-10000px;top:0;width:320px;visibility:hidden;pointer-events:none';
    copy.inert = true;
    document.body.append(copy);
    void copy.offsetHeight;
    copy.remove();
    idle(next);
  };
  idle(next);
}
// Fills the full set's grids as they come near `body`'s view (one observer
// per open picker).
let emojiFiller = null;
function emojiWatch(body, sections) {
  emojiFiller?.disconnect();
  emojiFiller = new IntersectionObserver((entries) => {
    for (const e of entries) {
      if (!e.isIntersecting) continue;
      emojiFill(e.target);
      emojiFiller?.unobserve(e.target);
    }
  }, { root: body, rootMargin: '150px 0px' });
  for (const sec of sections) for (const grid of sec.querySelectorAll('.emoji-grid')) if (!grid.filled) emojiFiller.observe(grid);
}
/**
 * The emoji picker (owner feedback 1): one fixed size, placed above its
 * button (or clamped inside the view), searching inside its own box. Every
 * Unicode emoji by group, with skin tones (the footer's hand; remembered on
 * this device) and the server's custom emoji first. The group bar under the
 * grid jumps to a group.
 */
function openEmojiPicker(anchor, onPick, target = null) {
  const pop = $('emoji-popover');
  // Not for a message that has gone (its row may still be drawn).
  if (!pop || sessionLocked || (target && !currentMessage(target))) return;
  const wrap = element('div', '', 'picker-shell emoji-picker');
  const search = document.createElement('input');
  search.type = 'search';
  search.placeholder = 'Search emoji…';
  search.className = 'picker-search';
  search.setAttribute('aria-label', 'Search emoji');
  const body = element('div', '', 'picker-body');
  const foot = element('div', '', 'emoji-foot');
  const groupsBar = element('div', '', 'emoji-groups');
  groupsBar.setAttribute('role', 'toolbar');
  groupsBar.setAttribute('aria-label', 'Emoji groups');
  const tone = element('button', '', 'emoji-tone');
  tone.type = 'button';
  let skin = emojiTone();
  const paintTone = () => {
    tone.textContent = TONE_SWATCH[skin];
    tone.title = 'Skin tone: ' + TONE_LABELS[skin];
    tone.setAttribute('aria-label', 'Skin tone: ' + TONE_LABELS[skin] + '. Change');
  };
  paintTone();
  foot.append(groupsBar, tone);
  const pick = (token) => {
    try { pop.hidePopover(); } catch {}
    onPick(token);
  };
  const cell = (glyph, title) => {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'emoji-cell';
    btn.textContent = btn.token = glyph;
    btn.title = title;
    btn.setAttribute('aria-label', title);
    return btn;
  };
  const section = (name, cells, id) => {
    const sec = element('div', '', 'picker-section');
    if (id) sec.dataset.group = id;
    sec.append(element('h4', name));
    const grid = element('div', '', 'emoji-grid');
    grid.append(...cells);
    sec.append(grid);
    return sec;
  };
  const customCells = (q) => (emojiCache?.list || []).filter((e) => !q || e.name.toLowerCase().includes(q)).map((em) => {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'emoji-cell';
    btn.title = ':' + em.name + ':';
    btn.setAttribute('aria-label', ':' + em.name + ':');
    const img = document.createElement('img');
    img.className = 'custom-emoji';
    img.alt = ':' + em.name + ':';
    const url = emojiCache.urls.get(em.hash);
    if (url) img.src = url;
    else emojiCache.ensureUrl(em).then((u) => { if (u) img.src = u; }).catch(() => {});
    btn.append(img);
    btn.token = ':' + em.name + ':';
    return btn;
  });
  // One listener for every cell (rc.3 PERF-02).
  body.addEventListener('click', (e) => {
    const btn = e.target.closest?.('.emoji-cell');
    if (btn?.token && body.contains(btn)) pick(btn.token);
  });
  let data = null;
  const render = () => {
    const q = search.value.trim().toLowerCase();
    const terms = q.split(/\s+/).filter(Boolean);
    body.replaceChildren();
    body.scrollTop = 0;
    const custom = customCells(q);
    if (custom.length) body.append(section('Server emoji', custom, 'custom'));
    if (!data) {
      body.append(element('p', 'Loading emoji…', 'empty'));
      return;
    }
    const glyph = (row) => (skin && row[4] ? row[4][skin - 1] : row[0]);
    if (terms.length) {
      const found = emojiSearch(data.EMOJI, terms);
      if (found.length) {
        // As the full set: glyphs only near the view (a one-letter search
        // finds hundreds).
        const sec = element('div', '', 'picker-section');
        sec.append(element('h4', 'Results'));
        const grids = emojiGrids(found.map((row) => {
          const btn = cell('', row[1]);
          btn.token = glyph(row);
          return btn;
        }));
        sec.append(...grids);
        for (const grid of grids.slice(0, 2)) emojiFill(grid);
        body.append(sec);
        emojiWatch(body, [sec]);
      }
    } else {
      const sections = emojiSections(data, skin);
      body.append(...sections);
      emojiWatch(body, sections);
    }
    groupsBar.hidden = terms.length > 0;
    if (!body.querySelector('.emoji-cell')) body.append(element('p', 'No matching emoji.', 'empty'));
  };
  const drawGroups = () => {
    const groups = [...(emojiCache?.list?.length ? [['custom', '⭐', 'Server emoji']] : []),
      ...(data ? data.EMOJI_GROUPS.map((name, g) => [String(g), data.EMOJI.find((row) => row[3] === g)?.[0] ?? '•', name]) : [])];
    groupsBar.replaceChildren(...groups.map(([id, icon, name]) => {
      const b = element('button', icon, 'emoji-group');
      b.type = 'button';
      b.title = name;
      b.setAttribute('aria-label', name);
      b.onclick = () => {
        const sec = body.querySelector('[data-group="' + id + '"]');
        // Its first rows drawn with the jump, not a frame later.
        for (const grid of [...sec?.querySelectorAll('.emoji-lazy') ?? []].slice(0, 2)) emojiFill(grid);
        if (sec) body.scrollTop = sec.offsetTop - body.offsetTop;
        sec?.querySelector('.emoji-cell')?.focus({ preventScroll: true });
      };
      return b;
    }));
  };
  tone.onclick = () => {
    skin = (skin + 1) % TONE_SWATCH.length;
    try { localStorage.setItem(EMOJI_TONE_KEY, String(skin)); } catch {}
    paintTone();
    const top = body.scrollTop;
    // The full set retints in place; results are drawn again.
    if (data && !search.value.trim()) emojiSections(data, skin);
    else render();
    body.scrollTop = top;
  };
  search.oninput = render;
  // From search, Enter picks the best match and ArrowDown moves into the
  // results (W8); in the grid the arrows move by cell and by row, and
  // ArrowUp from the first row returns to search.
  search.onkeydown = (e) => {
    if (composing(e)) return;
    const first = body.querySelector('.emoji-cell');
    if (e.key === 'Enter' && search.value.trim() && first) { e.preventDefault(); first.click(); }
    else if (e.key === 'ArrowDown' && first) { e.preventDefault(); first.focus(); }
  };
  body.onkeydown = (e) => {
    const cellNow = e.target.closest?.('.emoji-cell');
    if (!cellNow || !['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(e.key)) return;
    const cells = [...body.querySelectorAll('.emoji-cell')];
    const at = cells.indexOf(cellNow);
    let next = null;
    if (e.key === 'ArrowLeft') next = cells[at - 1];
    else if (e.key === 'ArrowRight') next = cells[at + 1];
    else {
      // The cell in the row above or below nearest in x.
      const r = cellNow.getBoundingClientRect();
      const down = e.key === 'ArrowDown';
      const near = cells.slice(Math.max(0, at - 40), at + 41);
      const rows = near.filter((c) => { const t = c.getBoundingClientRect().top; return down ? t > r.top + 2 : t < r.top - 2; });
      if (rows.length) {
        const rowTop = down ? Math.min(...rows.map((c) => c.getBoundingClientRect().top)) : Math.max(...rows.map((c) => c.getBoundingClientRect().top));
        const row = rows.filter((c) => Math.abs(c.getBoundingClientRect().top - rowTop) < 2);
        next = row.reduce((best, c) => Math.abs(c.getBoundingClientRect().left - r.left) < Math.abs(best.getBoundingClientRect().left - r.left) ? c : best);
      } else if (!down) { e.preventDefault(); search.focus(); return; }
    }
    if (next) { e.preventDefault(); next.focus(); }
  };
  render();
  drawGroups();
  wrap.append(search, body, foot);
  pop.replaceChildren(wrap);
  positionPopover(pop, anchor);
  if (target) {
    pop.target = target;
    emojiTargetWatch = onMessageContent(target, (msg) => {
      if (!msg && pop.target === target) { try { pop.hidePopover(); } catch {} }
    });
  }
  search.focus();
  loadEmojiData().then((mod) => {
    if (!wrap.isConnected) return;
    data = mod;
    const focusIn = wrap.contains(document.activeElement) ? document.activeElement : null;
    render();
    drawGroups();
    if (focusIn === search) search.focus();
  }).catch(() => {
    if (wrap.isConnected) body.replaceChildren(element('p', 'Emoji couldn’t load. Close and open the picker to try again.', 'empty'));
  });
}

// What renderBlocks reads and writes for a message's revealed spoilers. A
// different body (an edit) starts concealed again.
function spoilerMemory(id, body) {
  if (!id) return null;
  return {
    has: (g) => { const r = revealedSpoilers.get(id); return !!r && r.body === body && r.gs.has(g); },
    add: (g) => {
      let r = revealedSpoilers.get(id);
      if (!r || r.body !== body) revealedSpoilers.set(id, (r = { body, gs: new Set() }));
      r.gs.add(g);
    },
  };
}
const contentSig = (m) => JSON.stringify([m.body ?? '', m.kind ?? null, m.event ?? null, (m.attachments || []).map((f) => [f.attachment_id, f.sha256])]);
// The attachments whose bytes this device holds: one that goes (evicted by
// the cache budget) takes its preview, lightbox and download link with it.
const heldBytes = (m) => (m.attachments || []).filter((f) => f.blob).map((f) => f.attachment_id + ':' + f.sha256);
const seenOf = (m) => ({ sig: contentSig(m), seq: m.seq, bytes: heldBytes(m) });
// The content signal for `m` against what was last seen of it: its content
// changed, or bytes it held are gone.
function noteSeen(id, seen, m) {
  const now = seenOf(m);
  const lost = (seen.bytes || []).some((k) => !now.bytes.includes(k));
  contentSeen.set(id, now);
  if (now.sig !== seen.sig || lost) messageContent(id, m);
}
const contentId = (channelId, m) => channelId + ':' + rowKey(m);
function onMessageContent(id, fn) {
  let set = contentWatch.get(id);
  if (!set) contentWatch.set(id, (set = new Set()));
  set.add(fn);
  return () => {
    set.delete(fn);
    if (!set.size && contentWatch.get(id) === set) contentWatch.delete(id);
  };
}
// `why` 'evicted': the message is gone from this device's cache only (the
// host still has it); what shows it from here closes all the same.
function messageContent(id, msg, everyone = true, why = null) {
  for (const fn of [...(contentWatch.get(id) || []), ...(everyone ? contentWatch.get('*') || [] : [])]) {
    try { fn(msg, id, why); } catch (err) { console.error(err); }
  }
}
// What renderFeed read for the channel on screen (null when locked): fires
// for every message whose content changed or that is gone, and closes what
// still shows messages of other channels.
function noteContent(channelId, messages) {
  const read = new Map();
  for (const m of messages || []) read.set(contentId(channelId, m), m);
  const here = channelId + ':';
  for (const [id, seen] of [...contentSeen]) {
    if (!id.startsWith(here)) continue;
    const m = read.get(id);
    if (!m) { contentSeen.delete(id); messageContent(id, null); }
    else noteSeen(id, seen, m);
  }
  for (const [id, m] of read) if (!contentSeen.has(id)) contentSeen.set(id, seenOf(m));
  for (const id of [...contentWatch.keys()]) {
    if (id !== '*' && !id.startsWith(here)) messageContent(id, null, false);
  }
}
// What a committed sync of any channel, on screen or not, wrote: `changed`
// maps each seq it stored or removed to the stored row (null when removed).
// Every message this page has read there whose content differs from the
// last known, or that is gone, signals at once: the picker (existing tiles
// and held ones), the reply bar, the menu, an editor and the lightbox follow
// stored history without waiting for the channel's event or a render.
// Rows removed outside a sync (expired, evicted: the store's 'synced' with
// `removed`) come the same way, also for GIF tiles of rows not read since.
// Messages this device does not keep (a search's window of older messages)
// follow the host's word (`host`: seq to the host's row or null; with
// `complete`, rows it leaves out are gone); a row only this device dropped
// (`evicted`) signals as gone with why 'evicted'.
function noteSynced(channelId, changed, { host = null, evicted = null, complete = false } = {}) {
  const now = new Map(host || []);
  for (const [seq, m] of changed || []) if (m || !now.has(seq)) now.set(seq, m);
  if (!now.size && !complete) return;
  const here = channelId + ':';
  for (const [id, seen] of [...contentSeen]) {
    if (!id.startsWith(here)) continue;
    if (!now.has(seen.seq)) {
      if (complete) { contentSeen.delete(id); messageContent(id, null); }
      continue;
    }
    const m = now.get(seen.seq);
    if (!m || contentId(channelId, m) !== id) {
      contentSeen.delete(id);
      messageContent(id, null, true, !m && evicted?.has(seen.seq) && !host?.has(seen.seq) ? 'evicted' : null);
    } else noteSeen(id, seen, m);
  }
  if (!changed?.size) return;
  for (const [id, e] of [...seenGifs, ...heldGifs]) {
    if (e.channel !== channelId || !changed.has(e.seq)) continue;
    const m = changed.get(e.seq);
    if (!m || contentId(channelId, m) !== id) messageContent(id, null);
  }
}

// One teardown for a channel whose stored content was purged or may no
// longer be read here: access revoked, its lease expired, the channel
// deleted or left (the store's 'invalidate', also when another tab of this
// profile saw it). Its GIF tiles leave the index (an open picker redraws),
// its content snapshots and reveal memory go (restored access starts
// concealed), the reply bar, menu, lightbox and editors on its rows close,
// and its rows leave the feed.
function invalidateChannel(c, reason) {
  const here = c + ':';
  for (const [id, e] of [...seenGifs]) if (e.channel === c) dropGif(id);
  for (const [id, e] of [...heldGifs]) if (e.channel === c) heldGifs.delete(id);
  for (const id of [...revealedSpoilers.keys()]) if (id.startsWith(here)) revealedSpoilers.delete(id);
  for (const id of new Set([...contentSeen.keys(), ...contentWatch.keys()].filter((id) => id.startsWith(here)))) {
    contentSeen.delete(id);
    messageContent(id, null);
  }
  if (replyingTo?.channel === c) setReply(null);
  if ($('message-menu').channelId === c) closeMessageMenu();
  if (String($('emoji-popover')?.target || '').startsWith(here)) $('emoji-popover').hidePopover();
  if (lightboxFrom?.startsWith(here)) closeLightbox();
  for (const editor of [...openEditors]) if (editor.channel === c) editor.close();
  for (const key of [...editDrafts.keys()]) if (key.startsWith(editKey(c, ''))) editDrafts.delete(key);
  let recovered = false;
  for (const [key, e] of [...recoveredEdits]) if (e.channel === c) recovered = recoveredEdits.delete(key);
  if (recovered) drawRecoveredEdits();
  // Its thread pane and pinned and threads lists (work package 6) close and
  // are emptied; a thread draft is the user's own text and stays.
  if (threadView.channel === c) closeThread({ focus: false });
  if ($('context-dialog').channelId === c) closeMessageContext();
  for (const id of ['threads-menu', 'pins-menu']) if ($(id).channelId === c) closeListMenu(id);
  pendingThreadRead.delete(c);
  // Revoked (not a lapsed lease, which a check renews): drawn as locked
  // until a channel list includes it again. Either way its read state goes
  // (a renewed lease or a list brings it back).
  if (reason !== 'lease') revokedChannels.add(c);
  else lapsedChannels.add(c);
  dropReadState(c);
  if (channel?.channel_id === c) {
    $('feed').replaceChildren();
    renderFeed().catch(() => {});
  }
  window.dispatchEvent(new CustomEvent('noise:invalidated', { detail: { channel: c, reason } }));
}

// Channels the host has said this membership may no longer read, until a
// channel list includes them again: drawn as locked meanwhile, whatever
// storage still holds before its purge commits.
const revokedChannels = new Set();
// Private channels whose offline lease lapsed: no read state until a
// permission check renews it (the store's 'access').
const lapsedChannels = new Set();
// Every channel this page holds something of: indexed tiles, content
// snapshots, reveal memory, open surfaces, the channel on screen.
function heldChannels() {
  const ids = new Set();
  const add = (id) => { const c = Number(String(id).split(':')[0]); if (Number.isSafeInteger(c)) ids.add(c); };
  for (const id of [...contentSeen.keys(), ...contentWatch.keys(), ...revealedSpoilers.keys()]) if (id !== '*') add(id);
  for (const e of [...seenGifs.values(), ...heldGifs.values()]) ids.add(e.channel);
  for (const e of openEditors) if (e.channel != null) ids.add(e.channel);
  for (const key of editDrafts.keys()) add(key.split(':').slice(-2).join(':'));
  for (const e of recoveredEdits.values()) ids.add(e.channel);
  if (replyingTo?.channel != null) ids.add(replyingTo.channel);
  if ($('message-menu').channelId != null) ids.add($('message-menu').channelId);
  if (lightboxFrom) add(lightboxFrom);
  if (channel?.channel_id != null) ids.add(channel.channel_id);
  return ids;
}
// A list_channels reply is the host's word on access: every channel held
// here that it no longer lists is torn down in the same task, and the
// store purges its history (and tells the profile's other tabs) without
// waiting for its serial queue.
// `gen`: the accessGen when the list was asked for (its read states of a
// channel the page dropped since are left out).
function applyAccess(current, list, n, gen = accessGen) {
  if (current !== store || !Array.isArray(list?.channels)) return;
  const active = new Set([
    ...list.channels.filter((c) => c.accessible && (c.kind === 'text' || c.kind === 'voice')).map((c) => c.channel_id),
    ...(Array.isArray(list.dms) ? list.dms.map((d) => d.channel_id) : []),
  ]);
  for (const c of [...revokedChannels]) if (active.has(c)) revokedChannels.delete(c);
  listedDms = new Set(Array.isArray(list.dms) ? list.dms.map((d) => d.channel_id) : []);
  for (const c of heldChannels()) if (!active.has(c)) invalidateChannel(c, 'access');
  // Read states: only for channels the list includes, and the list's own.
  for (const id of [...readStates.keys()]) if (!active.has(id)) dropReadState(id);
  applyReadStates(list.read_state, { gen });
  current.applyChannelList(list, n).catch(() => {});
}

const GIF_PATH = /\.gif$/i;
let gifOrder = 0;
// Redraws an open picker's local tiles; set while one is open.
let gifPickerRefresh = null;
// Every change to what the index shows redraws its open consumers, once per
// task and before the next frame, whichever path made it (a feed render,
// an event, a sync, the content signal, the check on opening).
let gifRedraw = false;
function gifsChanged() {
  if (gifRedraw) return;
  gifRedraw = true;
  queueMicrotask(() => {
    gifRedraw = false;
    gifPickerRefresh?.();
  });
}
function dropGif(id) {
  if (seenGifs.delete(id)) gifsChanged();
}
function showGif(id, entry) {
  const old = seenGifs.get(id);
  seenGifs.delete(id);
  seenGifs.set(id, entry);
  if (!old || old.urls.join(' ') !== entry.urls.join(' ')) gifsChanged();
}
const rowKey = (m) => 'm:' + (m.message_id ?? 's' + m.seq);
const gifUrls = (links) => links.filter((u) => u.startsWith('https://') && GIF_PATH.test(new URL(u).pathname));
// True when stored history for the channel reflects every chat event seen for it.
function gifsCurrent(current, channelId) {
  return current.syncRuns(channelId).done >= (gifWant.get(channelId) ?? 0);
}
// What a feed render may index: only history read after the channel's
// latest event was synced, and only while no newer event has come.
function gifGate(current, channelId) {
  return { channel: channelId, events: gifEvents.get(channelId) ?? 0, ok: gifsCurrent(current, channelId) };
}
function noteGifs(gate, key, seq, body, links) {
  const id = gate.channel + ':' + key;
  if (gate.ok && (gifEvents.get(gate.channel) ?? 0) === gate.events) {
    heldGifs.delete(id);
    const urls = gifUrls(links);
    if (urls.length) showGif(id, { channel: gate.channel, key, seq, body, urls, at: ++gifOrder });
    else dropGif(id);
  } else {
    dropGif(id);
    // Drawn from history that may predate an event: the stored message
    // decides once a sync has caught up.
    heldGifs.set(id, { channel: gate.channel, key, seq, body, urls: [], at: ++gifOrder });
    confirmSoon(gate.channel);
  }
}
const confirming = new Set();
function confirmSoon(channelId) {
  if (confirming.has(channelId)) return;
  confirming.add(channelId);
  queueMicrotask(() => {
    confirming.delete(channelId);
    if (store) confirmGifs(store, channelId).catch(() => {});
  });
}
// Rows a channel's feed no longer has (deleted messages) leave the index.
function pruneGifs(channelId, keys) {
  for (const [id, e] of [...seenGifs]) if (e.channel === channelId && !keys.has(e.key)) dropGif(id);
  for (const [id, e] of [...heldGifs]) if (e.channel === channelId && !keys.has(e.key)) heldGifs.delete(id);
}
// The index follows the content signal too: a message that changed or went
// leaves it at once; its row, drawn again, or a later sync puts it back.
onMessageContent('*', (msg, id, why) => {
  // Row actions act on the message as it is now (an eviction leaves the
  // drawn row as it is).
  if (drawnMessages.has(id)) {
    if (msg) drawnMessages.set(id, msg);
    else if (why !== 'evicted') { drawnMessages.delete(id); closeOrphanSurfaces(); }
  }
  // A search's window of older messages follows it like the feed does.
  contextWindow.content(id, msg, why);
  if (!msg || revealedSpoilers.get(id)?.body !== (msg.body || '')) revealedSpoilers.delete(id);
  if (!msg) heldGifs.delete(id);
  else if (seenGifs.has(id)) heldGifs.set(id, { ...seenGifs.get(id), urls: [] });
  dropGif(id);
});
// A chat event (new message, edit or delete: events name only the channel):
// every tile from that channel leaves the index before anything else runs.
function gifEvent(current, channelId) {
  gifEvents.set(channelId, (gifEvents.get(channelId) ?? 0) + 1);
  gifWant.set(channelId, current.syncRuns(channelId).started + 1);
  for (const [id, e] of [...seenGifs]) {
    if (e.channel !== channelId) continue;
    heldGifs.set(id, e);
    dropGif(id);
  }
  return [...heldGifs.values()].some((e) => e.channel === channelId);
}
// After a sync: held entries come back from the message as stored now, if
// it still shows a GIF. A newer event leaves them for its own sync.
async function confirmGifs(current, channelId) {
  if (current !== store || !gifsCurrent(current, channelId)) return;
  const held = [...heldGifs].filter(([, e]) => e.channel === channelId);
  if (!held.length) return;
  const events = gifEvents.get(channelId) ?? 0;
  const found = await current.lookup(held.map(([, e]) => [e.channel, e.seq]));
  if (current !== store || (gifEvents.get(channelId) ?? 0) !== events) return;
  held.forEach(([id, e], i) => {
    if (heldGifs.get(id) !== e) return; // drawn again or pruned meanwhile
    heldGifs.delete(id);
    const m = found[i];
    if (!m || m.kind || rowKey(m) !== e.key) return;
    const urls = gifUrls(visibleLinks(parseMarkdown(m.body || '')));
    if (urls.length) showGif(id, { ...e, body: m.body || '', urls });
  });
}
// Held tiles are reconciled after every sync of their channel that finishes
// (the store's 'synced' event: this one, a full refresh, any other), not only
// after the sync an event asked for.
function syncForGifs(current, channelId) {
  gifAsked.set(channelId, gifWant.get(channelId) ?? 0);
  current.syncOne(channelId).catch(() => {});
}
// On opening the picker: the indexed messages, looked up by key in one read.
// Gone, expired or locked drops an entry; a body changed by a sync this tab
// had no event for is parsed again when the channel is current, else held.
async function recheckGifs(current) {
  const list = [...seenGifs];
  if (list.length) {
    const found = await current.lookup(list.map(([, e]) => [e.channel, e.seq]));
    if (current !== store) return;
    list.forEach(([id, e], i) => {
      if (seenGifs.get(id) !== e) return;
      const m = found[i];
      if (!m || m.kind || rowKey(m) !== e.key) dropGif(id);
      else if ((m.body || '') !== e.body) {
        dropGif(id);
        if (!gifsCurrent(current, e.channel)) { heldGifs.set(id, e); return; }
        const urls = gifUrls(visibleLinks(parseMarkdown(m.body || '')));
        if (urls.length) showGif(id, { ...e, body: m.body || '', urls });
      }
    });
  }
  // Held entries: confirmed now if their channel's sync has caught up,
  // else that sync tries again (it failed offline or was refused).
  for (const c of new Set([...heldGifs.values()].map((e) => e.channel))) {
    if (gifsCurrent(current, c)) confirmGifs(current, c).catch(() => {});
    else if (navigator.onLine) syncForGifs(current, c);
  }
}
// url -> label, each URL once, in the order they were seen.
function seenGifList() {
  if (!externalPreviews) return [];
  const list = new Map();
  for (const e of [...seenGifs.values()].sort((a, b) => a.at - b.at)) {
    for (const u of e.urls) if (!list.has(u)) list.set(u, (new URL(u).pathname.split('/').pop() || '').replace(GIF_PATH, '') || 'GIF');
  }
  return list.entries();
}

// `send`: where a picked GIF goes (the channel, or the open thread);
// `thread`: opened from the thread's reply box, which takes no files.
function openGifPicker(anchor, { send = sendQuickMessage, thread = false } = {}) {
  if (sessionLocked) return;
  const pop = $('gif-popover');
  if (!pop || !store || !channelSupportsChat(channel)) return;
  const current = store;
  // Edits and deletes elsewhere since those rows were drawn count too.
  const gifsChecked = recheckGifs(current);
  const wrap = element('div', '', 'picker-shell');
  const head = element('div', '', 'picker-head-row');
  const search = document.createElement('input');
  search.type = 'search';
  search.placeholder = 'Search KLIPY GIFs…';
  search.className = 'picker-search';
  const uploadInput = document.createElement('input');
  uploadInput.type = 'file';
  uploadInput.accept = 'image/gif,image/webp';
  uploadInput.hidden = true;
  const uploadBtn = element('button', 'Upload', 'chrome-btn');
  uploadBtn.type = 'button';
  uploadBtn.title = 'Upload GIF file';
  uploadBtn.onclick = () => uploadInput.click();
  uploadInput.onchange = async () => {
    const file = uploadInput.files[0];
    uploadInput.value = '';
    if (!file) return;
    try { pop.hidePopover(); } catch {}
    addFiles([file]);
    $('compose-form').requestSubmit();
  };
  if (thread) head.append(search);
  else head.append(search, uploadBtn, uploadInput);

  const tabs = element('div', '', 'gif-tabs');
  let activeTab = 'klipy';
  const tabBtns = new Map();
  for (const [id, label] of [['klipy', 'Trending / Search'], ['favorites', 'Favorites'], ['url', 'Paste URL']]) {
    const b = element('button', label, 'chrome-btn' + (id === activeTab ? ' is-active' : ''));
    b.type = 'button';
    b.onclick = () => {
      activeTab = id;
      for (const [k, el] of tabBtns) el.classList.toggle('is-active', k === activeTab);
      urlForm.hidden = activeTab !== 'url';
      paintSearch();
      renderActive();
    };
    tabBtns.set(id, b);
    tabs.append(b);
  }

  const urlForm = document.createElement('form');
  urlForm.className = 'gif-url-form';
  urlForm.hidden = true;
  const urlInput = document.createElement('input');
  urlInput.type = 'url';
  urlInput.placeholder = 'Paste HTTPS .gif URL…';
  urlInput.required = true;
  const sendUrlBtn = element('button', 'Send', 'chrome-btn is-active');
  sendUrlBtn.type = 'submit';
  urlForm.append(urlInput, sendUrlBtn);
  urlForm.onsubmit = async (e) => {
    e.preventDefault();
    const u = urlInput.value.trim();
    if (!/^https:\/\/.+/.test(u)) return;
    saveFavoriteGif(u);
    try { pop.hidePopover(); } catch {}
    await send(u);
  };

  const body = element('div', '', 'picker-body');
  const footer = element('div', '', 'gif-picker-footer');
  let klipyReq = 0;
  let klipyTimer = null;
  let klipyItems = [];
  let klipyPage = 1;
  let klipyHasNext = false;
  let klipyQuery = '';

  const renderTile = (item, { removable = false, favable = false } = {}) => {
    const card = element('div', '', 'gif-tile');
    const img = document.createElement('img');
    img.src = item.preview_url || item.url;
    img.alt = item.title || item.label || 'GIF';
    img.title = item.title || item.label || 'GIF';
    img.loading = 'lazy';
    img.referrerPolicy = 'no-referrer';
    img.onclick = async () => {
      try { pop.hidePopover(); } catch {}
      await send(item.url);
    };
    card.append(img);
    if (removable) {
      const rm = element('button', '×', 'gif-remove-btn');
      rm.type = 'button';
      rm.title = 'Remove favorite';
      rm.onclick = (e) => { e.stopPropagation(); removeFavoriteGif(item.url); renderLocal(search.value); };
      card.append(rm);
    } else if (favable) {
      const fav = element('button', '★', 'gif-remove-btn');
      fav.type = 'button';
      fav.title = 'Save to favorites';
      fav.onclick = (e) => {
        e.stopPropagation();
        saveFavoriteGif(item.url, item.title || '');
        fav.textContent = '✓';
        fav.disabled = true;
      };
      card.append(fav);
    }
    return card;
  };

  let localTicket = 0;
  let localQuery = null; // the query the local tiles show; null when they are not shown
  // Search is off where the server has no KLIPY key; owners learn how to
  // turn it on, everyone else just that it is off.
  let klipyOff = false;
  const isOwner = settings?.me?.rank === 'owner';
  const offText = 'GIF search isn’t enabled on this server.' + (isOwner ? ' Set NOISE_KLIPY_API_KEY on the server to turn it on.' : '');
  const paintSearch = () => {
    const off = (klipyOff && activeTab === 'klipy') || activeTab === 'url';
    const hadFocus = document.activeElement === search;
    search.disabled = off;
    search.placeholder = klipyOff && activeTab === 'klipy' ? 'GIF search is off on this server'
      : activeTab === 'favorites' ? 'Search your GIFs…' : activeTab === 'url' ? 'Paste a GIF link below' : 'Search KLIPY GIFs…';
    tabBtns.get('klipy').textContent = klipyOff ? 'Recent' : 'Trending / Search';
    // A disabled field drops focus to the page: keep it in the picker.
    if (off && hadFocus) (activeTab === 'url' ? urlForm.querySelector('input') : tabBtns.get(activeTab))?.focus();
  };
  const renderLocal = async (query = '') => {
    const ticket = ++localTicket, tab = activeTab;
    footer.textContent = klipyOff && tab === 'klipy' ? offText : '';
    await gifsChecked;
    // A newer render or another tab took over while the index was checked.
    if (current !== store || ticket !== localTicket || tab !== activeTab) return;
    drawLocal(query);
  };
  // Synchronous, so a chat event takes a tile out in the same task.
  gifPickerRefresh = () => {
    if (gifPickerRefresh !== refreshThis || current !== store || !wrap.isConnected) return;
    if (localQuery != null) drawLocal(localQuery);
  };
  const refreshThis = gifPickerRefresh;
  const drawLocal = (query) => {
    localQuery = query;
    const q = query.trim().toLowerCase();
    body.replaceChildren();
    const favs = loadFavoriteGifs().filter((g) => !q || g.label.toLowerCase().includes(q) || g.url.toLowerCase().includes(q));
    if (favs.length) {
      const sec = element('div', '', 'picker-section');
      sec.append(element('h4', 'Favorite GIFs'));
      const grid = element('div', '', 'gif-grid');
      for (const item of favs) grid.append(renderTile(item, { removable: true }));
      sec.append(grid);
      body.append(sec);
    }
    const recent = [...seenGifList()]
      .filter(([url, label]) => !favs.some((f) => f.url === url) && (!q || label.toLowerCase().includes(q) || url.toLowerCase().includes(q)));
    if (recent.length) {
      const sec = element('div', '', 'picker-section');
      sec.append(element('h4', 'Seen in Server'));
      const grid = element('div', '', 'gif-grid');
      for (const [url, label] of recent) grid.append(renderTile({ url, label }, { favable: true }));
      sec.append(grid);
      body.append(sec);
    }
    if (!body.childElementCount) {
      body.append(element('p', 'Star GIFs or paste a .gif URL to build your favorites.', 'empty'));
    }
  };

  const loadKlipy = async (query, page = 1, append = false) => {
    const reqId = ++klipyReq;
    klipyQuery = query.trim();
    if (!append) {
      localQuery = null;
      klipyItems = [];
      klipyPage = 1;
      body.replaceChildren(element('p', klipyQuery ? 'Searching KLIPY…' : 'Loading trending GIFs…', 'empty'));
    }
    try {
      const payload = klipyQuery
        ? { op: 'search', query: klipyQuery, page, per_page: 24 }
        : { op: 'trending', page, per_page: 24 };
      const res = await current.host('gifs', payload);
      if (reqId !== klipyReq || !pop.matches(':popover-open')) return;
      if (!res?.enabled) {
        // No KLIPY key on this server (W9): say so plainly, keep favorites
        // and GIFs seen here, and turn search off on this tab.
        klipyOff = true;
        if (activeTab === 'klipy') paintSearch();
        renderLocal(klipyQuery);
        return;
      }
      const nextItems = Array.isArray(res.items) ? res.items : [];
      klipyItems = append ? [...klipyItems, ...nextItems] : nextItems;
      klipyPage = res.page || page;
      klipyHasNext = !!res.has_next;
      localQuery = null;
      body.replaceChildren();
      if (!klipyItems.length) {
        body.append(element('p', klipyQuery ? 'No GIFs found for "' + klipyQuery + '".' : 'No trending GIFs available.', 'empty'));
      } else {
        const sec = element('div', '', 'picker-section');
        sec.append(element('h4', klipyQuery ? 'Results' : 'Trending on KLIPY'));
        const grid = element('div', '', 'gif-grid');
        for (const item of klipyItems) grid.append(renderTile(item, { favable: true }));
        sec.append(grid);
        body.append(sec);
        if (klipyHasNext) {
          const more = element('button', 'Load more GIFs', 'chrome-btn');
          more.type = 'button';
          more.style.width = '100%';
          more.onclick = () => loadKlipy(klipyQuery, klipyPage + 1, true);
          body.append(more);
        }
      }
      footer.textContent = 'Powered by KLIPY';
    } catch (err) {
      if (reqId !== klipyReq) return;
      renderLocal(klipyQuery);
      footer.textContent = 'KLIPY unavailable: ' + (err?.message || 'error');
    }
  };

  const renderActive = () => {
    if (activeTab === 'klipy' && klipyOff) {
      renderLocal('');
    } else if (activeTab === 'klipy') {
      loadKlipy(search.value, 1, false);
    } else if (activeTab === 'favorites') {
      renderLocal(search.value);
    } else {
      localQuery = null;
      ++localTicket;
      body.replaceChildren(element('p', 'Paste any HTTPS .gif URL above to send it and save to Favorites.', 'empty'));
      footer.textContent = '';
      urlInput.focus();
    }
  };

  search.oninput = () => {
    clearTimeout(klipyTimer);
    if (activeTab === 'favorites') {
      renderLocal(search.value);
    } else if (activeTab === 'klipy') {
      klipyTimer = setTimeout(() => loadKlipy(search.value, 1, false), 260);
    }
  };

  renderActive();
  wrap.append(head, tabs, urlForm, body, footer);
  pop.replaceChildren(wrap);
  positionPopover(pop, anchor);
  search.focus();
}

async function sendQuickMessage(text) {
  const current = store, selected = channel;
  if (!current || !channelSupportsChat(selected) || sendOp || sessionLocked) return;
  const release = takeSend();
  // The reply this message carries: cleared once it is queued, unless a
  // newer reply target was chosen meanwhile.
  const reply = replyingTo;
  try {
    await current.queue(selected.channel_id, text, [], reply ? { reply_to_seq: reply.seq } : {});
    release();
    if (replyingTo === reply) setReply(null);
    if (navigator.onLine) await current.syncOne(selected.channel_id);
  } catch (err) {
    handleError(err, current);
  } finally {
    release();
  }
}

// Take the send lock for one queue operation. The returned release frees it
// once, and only while this operation still holds it, so a finishing send
// never unlocks the one that started after it.
function takeSend() {
  const op = {};
  sendOp = op;
  syncSend();
  return () => {
    if (sendOp !== op) return;
    sendOp = null;
    syncSend();
  };
}

async function refreshExtras(current) {
  if (!current || current !== store) return;
  // The emoji set, ready before a picker opens: its cells too, built while
  // the page is idle (rc.3 PERF-02), so an open only lays out a screen.
  const idle = window.requestIdleCallback ?? setTimeout;
  idle(() => loadEmojiData().then((data) => idle(() => emojiWarm(emojiSections(data, emojiTone())))).catch(() => {}));
  try {
    await emojiCache?.refresh();
    const { clips = [] } = await current.host('account', { op: 'list_soundboard' });
    if (current === store) {
      soundboardClips = Array.isArray(clips) ? clips : [];
      settings?.setEntranceClips(soundboardClips);
    }
  } catch {}
}

async function openSoundboardPopover(anchor) {
  const pop = $('soundboard-popover');
  const current = store;
  const voiceCh = media?.call?.channel;
  if (!pop || !current || !voiceCh || sessionLocked) return;
  await refreshExtras(current);
  // The session, a lock or the call may have changed meanwhile.
  if (current !== store || sessionLocked || media?.call?.channel !== voiceCh) return;
  const wrap = element('div', '', 'picker-shell');
  const head = element('div', '', 'picker-head-row');
  head.append(element('strong', 'Soundboard'));
  const actions = element('div', '', 'sb-head-actions');
  const stopBtn = element('button', '', 'chrome-btn sb-icon-btn');
  stopBtn.type = 'button';
  stopBtn.dataset.action = 'soundboard-stop';
  stopBtn.setAttribute('aria-label', 'Stop all soundboard audio');
  stopBtn.title = 'Stop all soundboard audio';
  stopBtn.append(icon('square', 15));
  stopBtn.onclick = async () => {
    try { await current.host('soundboard', { op: 'stop', channel_id: voiceCh }); } catch {}
  };
  const manageBtn = element('button', '', 'chrome-btn sb-icon-btn');
  manageBtn.type = 'button';
  manageBtn.dataset.action = 'soundboard-manage';
  manageBtn.setAttribute('aria-label', 'Manage or upload soundboard clips');
  manageBtn.title = 'Manage / Upload';
  manageBtn.append(icon('upload', 15));
  manageBtn.onclick = () => {
    try { pop.hidePopover(); } catch {}
    settings?.open('soundboard');
  };
  actions.append(stopBtn, manageBtn);
  head.append(actions);

  const body = element('div', '', 'picker-body');
  if (!soundboardClips.length) {
    body.append(element('p', 'No soundboard clips yet. Use the upload button above to add an audio file.', 'empty'));
  } else {
    const grid = element('div', '', 'soundboard-grid');
    for (const clip of soundboardClips) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'sb-clip-btn';
      btn.title = clip.name;
      btn.append(
        element('span', clip.emoji || '🔊', 'sb-clip-emoji'),
        element('span', clip.name, 'sb-clip-name'),
      );
      btn.onclick = async () => {
        try {
          await current.host('soundboard', { op: 'play', channel_id: voiceCh, clip_id: clip.clip_id });
        } catch (err) {
          handleError(err, current);
        }
      };
      grid.append(btn);
    }
    body.append(grid);
  }
  wrap.append(head, body);
  pop.replaceChildren(wrap);
  positionPopover(pop, anchor);
}

const composerAnchor = button => $('compose-form').dataset.toolRow === 'grouped' ? $('compose-more') : button;
$('emoji-btn')?.addEventListener('click', (e) => {
  openEmojiPicker(composerAnchor(e.currentTarget), (token) => {
    const input = $('message');
    if (!input || input.disabled) return;
    const start = input.selectionStart ?? input.value.length;
    const end = input.selectionEnd ?? input.value.length;
    input.focus();
    input.setRangeText(token, start, end, 'end');
    // The same path as typing: the draft's revision moves on, so a send
    // still queueing does not clear this text.
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
});
$('gif-btn')?.addEventListener('click', (e) => openGifPicker(composerAnchor(e.currentTarget)));

// --- Full-size Image & GIF Lightbox with Zoom & Pan ---
// No bar (owner feedback rc.4): the picture alone over the scrim, with
// Download, Share and Close floating translucent over its top right corner
// while the pointer is over the picture or focus is on them (a tap shows or
// hides them on touch). Wheel, pinch (the browser's wheel with Ctrl) and a
// double-click zoom; + - 0 too. Esc, a click beside the picture and Close
// close it.
const lightboxState = { scale: 1, x: 0, y: 0, dragging: false, moved: false, startX: 0, startY: 0, originX: 0, originY: 0 };
let lightboxPlaceFrame = 0;
function applyLightboxTransform() {
  const img = $('lightbox-img');
  const stage = $('lightbox-stage');
  if (!img || !stage) return;
  if (lightboxState.scale <= 1.01) { lightboxState.x = 0; lightboxState.y = 0; }
  img.style.transform = `translate3d(${lightboxState.x}px, ${lightboxState.y}px, 0) scale(${lightboxState.scale})`;
  stage.classList.toggle('is-zoomed', lightboxState.scale > 1.01);
  if (lightboxState.dragging) placeLightboxOverlay();
  else settleLightboxOverlay();
}
function setLightboxZoom(nextScale) {
  lightboxState.scale = Math.max(0.5, Math.min(5, Math.round(nextScale * 20) / 20));
  applyLightboxTransform();
}
// The picture as drawn now, inside the stage (zoomed in, the part shown).
function lightboxPicture() {
  const img = $('lightbox-img'), stage = $('lightbox-stage');
  if (!img?.getAttribute('src') || !stage) return null;
  const r = img.getBoundingClientRect(), s = stage.getBoundingClientRect();
  const left = Math.max(r.left, s.left), right = Math.min(r.right, s.right);
  const top = Math.max(r.top, s.top), bottom = Math.min(r.bottom, s.bottom);
  return right > left && bottom > top ? { left, right, top, bottom, stage: s } : null;
}
// The controls sit inside the picture's top right corner (beside a picture
// narrower than they are, at its top right, kept inside the stage).
function placeLightboxOverlay() {
  const bar = $('lightbox-overlay'), pic = lightboxPicture();
  if (!bar || !pic) return;
  // Anchored by its right edge, so a width that settles later (icons, label)
  // keeps the corner.
  const inset = 8, s = pic.stage;
  bar.style.left = 'auto';
  const w = bar.offsetWidth, h = bar.offsetHeight;
  const right = Math.max(0, s.right - pic.right + inset), top = Math.max(0, pic.top - s.top + inset);
  // Kept wholly inside the stage, whatever the picture's pan or zoom.
  bar.style.right = Math.round(Math.min(right, Math.max(0, s.width - w - inset))) + 'px';
  bar.style.top = Math.round(Math.min(top, Math.max(0, s.height - h - inset))) + 'px';
}
// Place immediately and again on the next frame so reduced motion (0s
// transitions, no transitionend) settles on the final picture geometry;
// normal motion's transitionend/transitioncancel listeners cover the rest.
function settleLightboxOverlay() {
  const dlg = $('image-lightbox');
  if (!dlg?.open) return;
  placeLightboxOverlay();
  cancelAnimationFrame(lightboxPlaceFrame);
  lightboxPlaceFrame = requestAnimationFrame(() => {
    lightboxPlaceFrame = 0;
    if (dlg.open) placeLightboxOverlay();
  });
}
function lightboxHover(on) { $('image-lightbox')?.classList.toggle('is-hover', !!on); }
// A point over the picture or its controls.
function overLightboxPicture(x, y) {
  const pic = lightboxPicture(), bar = $('lightbox-overlay')?.getBoundingClientRect();
  const inside = (r) => !!r && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
  return inside(pic) || inside(bar);
}
let lightboxToastTimer = 0;
function lightboxToast(text) {
  const t = $('lightbox-toast');
  if (!t) return;
  t.textContent = text;
  t.hidden = false;
  clearTimeout(lightboxToastTimer);
  lightboxToastTimer = setTimeout(() => { t.hidden = true; }, 2200);
}
// The image's bytes as a PNG (the clipboard takes PNG only): a GIF, JPEG or
// WebP is drawn once to a canvas. The picture on screen (`img`, decoded
// already) is used when it can be; otherwise its bytes are fetched. A
// picture this page may not read (another site's, without CORS) fails.
function canvasPng(source, width, height) {
  const canvas = document.createElement('canvas');
  canvas.width = width;
  canvas.height = height;
  canvas.getContext('2d').drawImage(source, 0, 0);
  return new Promise((resolve, reject) => canvas.toBlob((b) => (b ? resolve(b) : reject(Error('no image'))), 'image/png'));
}
async function imagePng(src, img = null) {
  if (img?.complete && img.naturalWidth && (img.currentSrc || img.src) === src) {
    // Another site's picture taints the canvas: then its bytes are fetched.
    try { return await canvasPng(img, img.naturalWidth, img.naturalHeight); } catch {}
  }
  const res = await fetch(src, { credentials: 'same-origin' });
  if (!res.ok) throw Error('HTTP ' + res.status);
  const blob = await res.blob();
  if (blob.type === 'image/png') return blob;
  const bmp = await createImageBitmap(blob);
  try { return await canvasPng(bmp, bmp.width, bmp.height); } finally { bmp.close?.(); }
}
const canCopyImages = () => typeof ClipboardItem === 'function' && !!navigator.clipboard?.write;
// Copies the picture itself (image/png) where the clipboard allows it, on
// the web and in the Windows app; false otherwise (no image clipboard,
// another site's picture, a refusal). Never its address instead (owner
// feedback rc.8: a copied picture pasted as a link).
async function copyImage(src, img = null) {
  if (!src || !canCopyImages()) return false;
  try {
    // The item is made at once (still inside the click's activation); its
    // bytes follow.
    await navigator.clipboard.write([new ClipboardItem({ 'image/png': imagePng(src, img) })]);
    return true;
  } catch {
    return false;
  }
}
const COPY_IMAGE_FAILED = 'Couldn’t copy the picture. Download it, or copy its link from the menu.';
// Ctrl C on a picture that has focus (a message's image, the viewer)
// copies the picture, not its address or the page's selection.
async function copyFocusedImage(img, done) {
  const src = img.media?.src || img.currentSrc || img.src;
  if (await copyImage(src, img)) return copied(null, 'Image copied.');
  done(canCopyImages() ? COPY_IMAGE_FAILED : 'This browser can’t copy pictures.');
}
document.addEventListener('keydown', (e) => {
  if (e.defaultPrevented || !(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey || e.key.toLowerCase() !== 'c') return;
  const img = document.activeElement?.closest?.('img.post-image, img.inline-media-preview');
  const sel = getSelection();
  if (!img || (sel && !sel.isCollapsed && String(sel).trim())) return;
  e.preventDefault();
  void copyFocusedImage(img, status);
});
// `from`: the message the image belongs to ({ id, shows(msg) }); the
// lightbox closes when that message no longer shows it.
let lightboxWatch = null;
let lightboxFrom = null; // the content id of the message it shows, if any
// What Share offers: the file (attachments), the address (another site's
// picture), else this message's link.
let lightboxShare = null;
// What a closed lightbox keeps: nothing (also called directly by teardown,
// before the dialog's close event).
function clearLightbox() {
  cancelAnimationFrame(lightboxPlaceFrame);
  lightboxPlaceFrame = 0;
  lightboxWatch?.();
  lightboxWatch = null;
  lightboxFrom = null;
  lightboxOutbox = null;
  lightboxShare = null;
  $('lightbox-img')?.removeAttribute('src');
  if ($('lightbox-img')) $('lightbox-img').alt = '';
  if ($('lightbox-title')) $('lightbox-title').textContent = '';
  $('lightbox-download')?.removeAttribute('href');
  $('lightbox-download')?.removeAttribute('download');
  if ($('lightbox-toast')) $('lightbox-toast').hidden = true;
  lightboxHover(false);
}
// Closed and emptied in one step (the dialog's close event comes later).
function closeLightbox() {
  if ($('image-lightbox')?.open) $('image-lightbox').close();
  clearLightbox();
}
// `outbox`: the id of the queued item whose file or link preview it shows;
// it closes when that item is no longer queued (sent, or discarded here or
// in another tab).
let lightboxOutbox = null;
function closeGoneOutboxPreview(outbox) {
  if (lightboxOutbox != null && !outbox.some((o) => o.id === lightboxOutbox)) closeLightbox();
}
export function openImageLightbox({ src, title = 'Image', downloadUrl = null, downloadName = '', external = false, from = null, outbox = null } = {}) {
  const dlg = $('image-lightbox');
  const img = $('lightbox-img');
  const dl = $('lightbox-download');
  if (!dlg || !img || !src || sessionLocked || (from && !currentMessage(from.id))) return;
  lightboxWatch?.();
  lightboxWatch = from && onMessageContent(from.id, (msg) => { if (!msg || !from.shows(msg)) closeLightbox(); });
  lightboxFrom = from?.id ?? null;
  lightboxOutbox = outbox;
  lightboxShare = { src, name: downloadName || title, external, cid: from?.id ?? null };
  if ($('lightbox-copy')) $('lightbox-copy').hidden = !canCopyImages();
  if ($('lightbox-share')) $('lightbox-share').hidden = !canOpenShareSheet();
  lightboxState.scale = 1;
  lightboxState.x = 0;
  lightboxState.y = 0;
  img.src = src;
  img.alt = title;
  img.referrerPolicy = external ? 'no-referrer' : '';
  $('lightbox-title').textContent = title;
  $('lightbox-toast').hidden = true;
  if (dl) {
    if (downloadUrl) {
      dl.hidden = false;
      dl.href = downloadUrl;
      const label = downloadName ? 'Download' : 'Open original';
      if (downloadName) dl.setAttribute('download', downloadName); else dl.removeAttribute('download');
      // A download stays here: a new tab would open blank or be blocked.
      dl.target = downloadName ? '' : '_blank';
      dl.setAttribute('aria-label', label);
      dl.title = label;
      setIcon(dl, downloadName ? 'download' : 'link');
    } else {
      dl.hidden = true;
    }
  }
  lightboxHover(false);
  applyLightboxTransform();
  // Focus goes back to what opened it when it closes (surfaceClosed).
  if (!dlg.open) { surfaceOpened(dlg, document.activeElement); dlg.showModal(); }
  $('lightbox-close')?.focus();
  settleLightboxOverlay();
}
// Copy: the picture itself, as the context menu's Copy image.
async function copyLightboxImage() {
  if (!lightboxShare) return;
  if (await copyImage(lightboxShare.src, $('lightbox-img'))) copied($('lightbox-copy'), 'Image copied.');
  else lightboxToast(canCopyImages() ? 'Couldn’t copy the picture' : 'This browser can’t copy pictures');
}
// Share: the platform's share sheet where there is one (the file itself
// where it takes files, another site's picture by its address); otherwise
// the picture is copied, or its link, and a toast says which.
// Without the system's share sheet there is nothing Share could open.
const canOpenShareSheet = () => typeof navigator.share === 'function';
async function shareLightbox() {
  const it = lightboxShare;
  if (!it) return;
  const msg = it.cid ? currentMessage(it.cid) : null;
  const link = it.external ? it.src : msg ? messageLink(cidChannel(it.cid), msg) : null;
  if (canOpenShareSheet()) {
    try {
      if (!it.external) {
        const blob = await (await fetch(it.src)).blob();
        const file = new File([blob], it.name || 'image', { type: blob.type || 'image/png' });
        if (navigator.canShare?.({ files: [file] })) { await navigator.share({ files: [file], title: it.name }); return; }
      } else if (navigator.canShare?.({ url: it.src }) !== false) {
        await navigator.share({ title: it.name, url: it.src });
        return;
      }
    } catch (e) {
      if (e?.name === 'AbortError') return; // closed by the person
    }
  }
  if (await copyImage(it.src, $('lightbox-img'))) { lightboxToast('Image copied'); return; }
  if (link) {
    try { await navigator.clipboard.writeText(link); interactionCue('copy'); lightboxToast('Link copied'); return; } catch {}
  }
  lightboxToast('Sharing isn’t available here');
}
(() => {
  const dlg = $('image-lightbox');
  const stage = $('lightbox-stage');
  const img = $('lightbox-img');
  if (!dlg || !stage || !img) return;
  $('lightbox-close')?.addEventListener('click', () => dlg.close());
  $('lightbox-share')?.addEventListener('click', () => { shareLightbox(); });
  $('lightbox-copy')?.addEventListener('click', () => { void copyLightboxImage(); });
  dlg.addEventListener('click', (e) => { if (e.target === dlg || e.target === stage) dlg.close(); });
  dlg.addEventListener('close', clearLightbox);
  dlg.addEventListener('keydown', (e) => {
    if (e.target.closest?.('.lightbox-overlay') && (e.key === 'Enter' || e.key === ' ')) return;
    if (e.key === '+' || e.key === '=') { e.preventDefault(); setLightboxZoom(lightboxState.scale * 1.25); }
    else if (e.key === '-') { e.preventDefault(); setLightboxZoom(lightboxState.scale / 1.25); }
    else if (e.key === '0') { e.preventDefault(); setLightboxZoom(1); }
    else if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'c' && !String(getSelection() || '').trim()) { e.preventDefault(); void copyLightboxImage(); }
  });
  // The controls show while a mouse or pen is over the picture.
  dlg.addEventListener('pointermove', (e) => { if (e.pointerType !== 'touch') lightboxHover(overLightboxPicture(e.clientX, e.clientY)); });
  dlg.addEventListener('pointerleave', (e) => { if (e.pointerType !== 'touch') lightboxHover(false); });
  img.addEventListener('load', settleLightboxOverlay);
  // Once the picture's zoom or the dialog's opening (it scales in) settles.
  for (const type of ['transitionend', 'transitioncancel']) {
    dlg.addEventListener(type, (e) => { if (e.target === img || e.target === dlg) placeLightboxOverlay(); });
  }
  // The stage and the picture (it settles as it decodes).
  if (typeof ResizeObserver === 'function') {
    const ro = new ResizeObserver(() => { if (dlg.open) placeLightboxOverlay(); });
    ro.observe(stage);
    ro.observe(img);
  }
  stage.addEventListener('wheel', (e) => {
    e.preventDefault();
    const factor = e.deltaY < 0 ? 1.15 : 1 / 1.15;
    setLightboxZoom(lightboxState.scale * factor);
  }, { passive: false });
  img.addEventListener('dblclick', (e) => {
    e.stopPropagation();
    setLightboxZoom(lightboxState.scale > 1.05 ? 1 : 2);
  });
  img.addEventListener('pointerdown', (e) => {
    lightboxState.moved = false;
    lightboxState.startX = e.clientX;
    lightboxState.startY = e.clientY;
    if (lightboxState.scale <= 1.01) return;
    e.preventDefault();
    lightboxState.dragging = true;
    lightboxState.originX = lightboxState.x;
    lightboxState.originY = lightboxState.y;
    img.setPointerCapture?.(e.pointerId);
    stage.classList.add('is-dragging');
  });
  img.addEventListener('pointermove', (e) => {
    if (Math.hypot(e.clientX - lightboxState.startX, e.clientY - lightboxState.startY) > 6) lightboxState.moved = true;
    if (!lightboxState.dragging) return;
    lightboxState.x = lightboxState.originX + (e.clientX - lightboxState.startX);
    lightboxState.y = lightboxState.originY + (e.clientY - lightboxState.startY);
    applyLightboxTransform();
  });
  const endDrag = () => {
    if (!lightboxState.dragging) return;
    lightboxState.dragging = false;
    stage.classList.remove('is-dragging');
  };
  // A tap on the picture shows or hides the controls on touch.
  img.addEventListener('pointerup', (e) => {
    endDrag();
    if (e.pointerType === 'touch' && !lightboxState.moved) lightboxHover(!dlg.classList.contains('is-hover'));
  });
  img.addEventListener('pointercancel', endDrag);
})();

// ------------------------------------------------------------ text chat
// Work package 3 (mockup `chat`): grouped messages, markdown, the hover
// toolbar, replies with a connector, go-live event rows, the NEW divider and
// the unread / jump bars. Parsing and grouping live in chat.mjs.

const STREAM_CODEC = { av1: 'AV1', h264: 'H.264', h265: 'H.265', hevc: 'H.265', vp9: 'VP9', vp8: 'VP8' };
// "AV1 · 4K60", "H.264 · 1080p60": what a go-live row says about the stream.
function streamSpec(info) {
  const parts = [];
  if (info?.codec) parts.push(STREAM_CODEC[String(info.codec).toLowerCase()] || String(info.codec).toUpperCase());
  const h = Number(info?.height) || 0, fps = Number(info?.fps) || 0;
  if (h) parts.push((h >= 2160 ? '4K' : h + 'p') + (fps ? fps : ''));
  return parts.join(' · ');
}
const timeAttr = (ms) => new Date(ms).toISOString();
function timeEl(ms, className) {
  const t = element('time', clock.format(ms), className);
  t.dateTime = timeAttr(ms);
  t.title = joinedDate.format(ms) + ' ' + clock.format(ms);
  return t;
}
const myName = () => settings?.me?.display_name || '';
const memberNames = () => [...new Set([...members.values(), myName()].filter(Boolean))];
const roomName = (id, fallback) => settings?.channels?.find((c) => c.channel_id === id)?.name || fallback || 'a voice room';
function interactionCue(kind) {
  return !sessionLocked && !!media?.cue(kind);
}

// Copy to the clipboard and say so on the control that asked.
function copied(control, text = 'Copied.') {
  const target = $('image-lightbox')?.open ? $('lightbox-copy-status') : $('copy-status');
  target.replaceChildren(document.createTextNode(text));
  const icon = control?.querySelector('use');
  if (!icon) return;
  const original = icon.getAttribute('href');
  if (original === '#i-check') return;
  icon.setAttribute('href', '#i-check');
  setTimeout(() => { if (icon.getAttribute('href') === '#i-check') icon.setAttribute('href', original); }, 1500);
}
async function copyText(text, control) {
  try {
    await navigator.clipboard.writeText(text);
    if (/^https?:/.test(text)) interactionCue('copy');
    copied(control);
  } catch {
    status('Copy was blocked by the browser.');
  }
}

// Where the reader is, per open channel. newAfter is the host's read marker
// when the channel was opened (the session's NEW divider sits after it);
// awaitRead: opened before the host's state arrived, which then sets it.
// pending counts messages that arrived while the reader was scrolled up.
const feedView = { channel: null, newAfter: null, latest: 0, pending: 0, awaitRead: false, hydrated: false, locked: false };
const feedSyncedStores = new WeakSet();
const MAX_LIVE_ANNOUNCE = 3;
// The rows the feed draws (rc.3 PERF-01, context-window.mjs FeedWindow).
const feedWin = new FeedWindow();

// ------------------------------------------------------------ read state
// The host keeps one read marker per member and channel (work package 4):
// channel lists, mark_read and set_notifications replies, and chat and read
// events all carry whole read states, and the newest of each channel wins
// (chat.mjs newerReadState). markRead() is the one place that reports a
// channel read; it also fires noise:read.
function clearReadStates() {
  readStates.clear();
  pendingRead.clear();
  arrivalsUnlisted.clear();
  notifiedThrough.clear();
  notifiedBefore.clear();
  notifiedBaseline.clear();
  lapsedChannels.clear();
  readNotifyReady = false;
  readHeld = false;
  accessGen++;
  droppedAt.clear();
  clearTimeout(muteTimer);
  closeNotifyMenu();
}
// The state as shown here: this device's unconfirmed read applied, and a
// timed mute that has run out since the host sent it ended.
function stateOf(id) {
  const s = readStates.get(id);
  if (!s) return null;
  // This device's unconfirmed reads: the channel's, then its threads'.
  const local = withThreadReads(withLocalRead(s, pendingRead.get(id)), pendingThreadRead.get(id));
  return local.muted && local.mutedUntil && Date.now() >= local.mutedUntil ? { ...local, muted: false } : local;
}
// What a sidebar row shows for channel `c`. While the session is locked,
// private channels and DMs show nothing (decision 11).
function channelUnread(c) {
  if (sessionLocked && (c.private || c.isDm)) return unreadView(null);
  return unreadView(stateOf(c.channel_id), { open: c.channel_id === channel?.channel_id && chatVisible() });
}
// `gen`: the accessGen when the states were asked for: a state for a
// channel this page dropped since is left out (the page may have lost it).
// `whole`: every channel this member can read, so a state held for any
// other goes (unless part of the reply was stale).
function applyReadStates(list, { notify = false, gen = accessGen, whole = false } = {}) {
  if (!Array.isArray(list) || !store) return;
  const current = list.filter((s) => !((droppedAt.get(s?.channel_id) ?? -1) > gen));
  if (whole && current.length === list.length) {
    const listed = new Set(list.map((s) => s?.channel_id));
    for (const id of [...readStates.keys()]) if (!listed.has(id)) dropReadState(id);
  }
  let changed = false;
  for (const raw of current) {
    if (lapsedChannels.has(raw?.channel_id)) continue;
    const held = readStates.get(raw?.channel_id);
    if (!newerReadState(held, raw)) continue;
    const s = { ...readState(raw) };
    // A bulk reply that had to leave this channel's thread entries out
    // (contract v3.7 `threads_trimmed`) changes nothing they say when its
    // counters match the held state's: keep the entries held.
    if (s.threads_trimmed && held && !held.threads_trimmed && READ_COUNTERS.every((k) => held[k] === s[k])) {
      Object.assign(s, { threads: held.threads, threads_more: held.threads_more, threads_trimmed: false });
    }
    // A timed mute's end, on this device's clock: converted once, when the
    // host's state arrives (a saved one keeps the end it had), from the
    // host's own times (its end, on the host's clock) where it sent them.
    if (!Number.isSafeInteger(raw.mutedUntil)) {
      s.mutedUntil = !s.muted ? null
        : Number.isSafeInteger(s.muted_until_ms) && Number.isSafeInteger(s.sampled_ms) ? s.muted_until_ms - hostSkew(s.sampled_ms)
        : Number.isSafeInteger(s.mute_left_ms) ? Date.now() + s.mute_left_ms : null;
    }
    readStates.set(s.channel_id, s);
    if ((pendingRead.get(s.channel_id) ?? -1) <= s.last_read_seq) pendingRead.delete(s.channel_id);
    settleThreadReads(s);
    noteArrivals(s, notify);
    changed = true;
    if (s.threads_trimmed && s.channel_id === channel?.channel_id) fetchTrimmedThreads(s.channel_id);
    // A channel opened before its state arrived: the divider goes after the
    // host's marker.
    if (feedView.channel === s.channel_id && feedView.awaitRead) {
      feedView.awaitRead = false;
      feedView.newAfter = s.last_read_seq;
      if (channel?.channel_id === s.channel_id) renderFeed().catch(() => {});
    }
  }
  if (!changed) return;
  scheduleMuteEnd();
  rememberReadStates();
  readChanged();
}
// The host's clock less this page's, from the read states' samples: the
// largest offset of the last minute's (the reply that came back quickest
// says it best; a slow one reads the host's clock as behind). Samples go
// after a minute, so a clock that jumps is followed.
const clockSamples = [];
function hostSkew(sampled) {
  const at = performance.now();
  clockSamples.push({ at, skew: sampled - Date.now() });
  while (at - clockSamples[0].at > 60_000) clockSamples.shift();
  return Math.max(...clockSamples.map((x) => x.skew));
}
// The open channel's thread entries, when a bulk reply left them out
// (`threads_trimmed`): its state alone always holds them. Once per state.
const trimmedAsks = new Map();
function fetchTrimmedThreads(id) {
  const current = store, held = readStates.get(id), gen = accessGen;
  if (!current || !held?.threads_trimmed) return;
  const key = READ_COUNTERS.map((k) => held[k]).join(':');
  if (trimmedAsks.get(id) === key) return;
  trimmedAsks.set(id, key);
  current.host('history', { op: 'read_state', channel_ids: [id] }).then((r) => {
    if (store === current) applyReadStates(r?.read, { gen });
  }).catch(() => trimmedAsks.delete(id));
}
// Every readable channel's state, from the host.
function fetchReadStates(current) {
  const gen = accessGen;
  return current.host('history', { op: 'read_state' }).then((r) => {
    if (store === current) applyReadStates(r?.read, { gen, whole: true });
  });
}
// One repaint per task, however many states arrived.
function readChanged() {
  if (readPaint) return;
  readPaint = true;
  queueMicrotask(() => {
    readPaint = false;
    paintUnread();
    publishUnread();
    redrawNotifyMenu();
    syncVoiceChatLayout();
    if (feedView.channel === channel?.channel_id) syncFeedBars();
    // Thread rows and the pane's "new" follow the threads' unread state.
    syncThreadUnread();
  });
}
// A timed mute ends here when its time is up (the host says so on the next
// state too).
// One timer, for the next mute end still to come; none once all have
// passed.
function scheduleMuteEnd() {
  clearTimeout(muteTimer);
  muteTimer = 0;
  const now = Date.now();
  const ends = [...readStates.values()].filter((s) => s.muted && s.mutedUntil > now).map((s) => s.mutedUntil);
  if (!ends.length) return;
  muteTimer = setTimeout(() => { readChanged(); scheduleMuteEnd(); }, Math.min(2 ** 31 - 1, Math.min(...ends) - now + 1));
}
// The one way a channel's read state leaves this page (its access went, a
// lease lapsed, the channel went): its counts and pending read go, the
// saved view drops it, an open notification menu for it closes, and read
// states asked for before now are stale.
function dropReadState(id) {
  search.dropChannel(id);
  if (contextWindow.drop(id) && channel?.channel_id === id) renderFeed().catch(() => {});
  droppedAt.set(id, ++accessGen);
  pendingRead.delete(id);
  arrivalsUnlisted.delete(id);
  const through = notifiedThrough.get(id);
  if (through != null) notifiedBefore.set(id, Math.max(notifiedBefore.get(id) ?? 0, through));
  notifiedThrough.delete(id);
  notifiedBaseline.delete(id);
  if ($('notify-menu').channelId === id) closeNotifyMenu();
  if (!readStates.delete(id)) return;
  scheduleMuteEnd();
  rememberReadStates();
  readChanged();
}
// The locked view draws from these (offline.mjs restoredReply): public
// channels only, kept on the profile.
let rememberTimer = 0;
function rememberReadStates() {
  clearTimeout(rememberTimer);
  const current = store;
  rememberTimer = setTimeout(() => { if (current === store && !sessionLocked) current?.rememberRead([...readStates.values()]); }, 1000);
}
// Sidebar rows: bold with a pill for unread, a red count for mentions, and
// "muted" on muted channels. Painted in place, so a count never rebuilds
// the sidebar.
function paintMutedBell() {
  $('head-notifications').hidden = !channelSupportsChat(channel) || !channelUnread(channel).muted;
}
function paintUnread() {
  paintMutedBell();
  const known = new Map([...(settings?.channels || []), ...dmList].map((c) => [c.channel_id, c]));
  for (const button of sidebarRows()) {
    const c = known.get(Number(button.dataset.id));
    if (!c) continue;
    const view = channelUnread(c);
    button.classList.toggle('has-unread', view.bold);
    button.classList.toggle('is-muted', view.muted);
    let label = button.querySelector(':scope > .channel-muted');
    if (view.muted && !label) {
      label = element('span', '', 'channel-muted');
      label.append(svgUse('belloff', 's'), element('span', 'muted', 'sr-only'));
      label.setAttribute('aria-hidden', 'true');
      // An inbox row's name sits in its two-line text; the label follows that.
      button.querySelector(':scope > .inbox-text, :scope > .channel-name')?.after(label);
    } else if (!view.muted) label?.remove();
    let badge = button.querySelector(':scope > .channel-badge');
    if (view.mentions && !badge) {
      badge = element('span', '', 'badge channel-badge tabular');
      badge.setAttribute('aria-hidden', 'true');
      button.append(badge);
    } else if (!view.mentions) badge?.remove();
    if (badge && view.mentions) badge.textContent = badgeCount(view.mentions);
    // The same, for screen readers (the label and badge are hidden from them).
    const parts = [];
    if (view.muted) parts.push('muted');
    if (view.mentions) parts.push(view.mentions === 1 ? '1 mention' : badgeCount(view.mentions) + ' mentions');
    else if (view.bold) parts.push('unread');
    const said = parts.length ? ', ' + parts.join(', ') : '';
    let sr = button.querySelector('.channel-state');
    if (said && !sr) button.querySelector('.channel-name')?.append(sr = element('span', '', 'sr-only channel-state'));
    else if (!said) sr?.remove();
    if (sr && sr.textContent !== said) sr.textContent = said;
  }
}
// The read marker for channel `id` as this device knows it: the host's, or
// this device's own newer read; null before the host's state arrives.
function readMarker(id) {
  const s = stateOf(id);
  return s ? Math.max(s.last_read_seq, pendingRead.get(id) ?? 0) : null;
}
// mark_read, one request per channel at a time; a newer read waits for it.
const marking = new Set();
async function sendMarks(current, id) {
  if (marking.has(id)) return;
  marking.add(id);
  try {
    while (current === store && !sessionLocked) {
      const seq = pendingRead.get(id);
      if (seq == null || (readStates.get(id)?.last_read_seq ?? -1) >= seq) break;
      const gen = accessGen;
      const reply = await current.host('history', { op: 'mark_read', channel_id: id, seq });
      if (current !== store) return;
      applyReadStates([reply?.read], { gen });
      // The host clamps to its newest message: never ask twice for the same.
      if ((reply?.read?.last_read_seq ?? seq) < seq && pendingRead.get(id) === seq) pendingRead.delete(id);
    }
  } catch {
    // Kept: the next refresh sends it again (flushMarks).
  } finally {
    marking.delete(id);
  }
}
function flushMarks(current = store) {
  for (const id of pendingRead.keys()) sendMarks(current, id);
}
// The feed is on screen: a text channel, or a voice room with its chat open,
// and no drawer over it (phones and narrow windows).
function chatVisible() {
  return channelSupportsChat(channel) && !(channel.kind === 'voice' && !voiceChatOpen) &&
    document.body.dataset.navOpen !== 'true' && document.body.dataset.peopleOpen !== 'true' && !threadCovers();
}
// Something covers the feed: a dialog (Settings, Unsent, the lightbox…) or
// an open menu, picker or card. One rule for reading (feedReadable) and for
// the feed's keys (Esc, Shift+PgUp): while it holds, they belong to it.
function overlayOpen() {
  return !!document.querySelector('dialog[open], :popover-open') || search.covers();
}
// The one rule for reading without being asked: the feed is on screen
// (chatVisible), nothing covers it, it shows the present (not a search's
// window of older messages), and the window has focus and is shown.
function feedReadable() {
  return !!store && !sessionLocked && chatVisible() && !overlayOpen() && !contextWindow.open(channel?.channel_id) && document.hasFocus() && !document.hidden;
}
// Reading happens only while the feed is readable: messages that arrive
// while you are in a game, in Settings, or while a voice room's chat is
// closed stay new. Once a read was held back, the next one waits for the
// reader to be back at the feed (`cause`): input in the window, the
// window gaining focus, a channel opened, or a message arriving while it
// is readable. Closing what covered the feed reads nothing by itself.
// Explicit actions (Esc, sending, jumping to the present) pass force.
const READ_SIGNALS = new Set(['open', 'arrival', 'focus', 'input']);
function markRead(force = false, cause = 'render') {
  if (!store || sessionLocked || !chatVisible() || feedView.channel !== channel.channel_id || !feedView.latest) return;
  if (!force) {
    if (!feedReadable()) { readHeld = true; return; }
    if (readHeld && !READ_SIGNALS.has(cause)) return;
  }
  readHeld = false;
  const id = channel.channel_id, seq = feedView.latest;
  // Never for a channel this page may no longer read (not even when asked).
  if (revokedChannels.has(id) || lapsedChannels.has(id)) return;
  // The host's marker first (the NEW divider comes from it), unless asked.
  if (!readStates.has(id) && !force) return;
  if ((readMarker(id) ?? -1) >= seq) return;
  pendingRead.set(id, seq);
  window.dispatchEvent(new CustomEvent('noise:read', { detail: { channel_id: id, seq } }));
  readChanged();
  syncFeedBars();
  sendMarks(store, id);
}
// Esc: the channel is read; the divider and both bars go.
function clearNew() {
  if (feedView.channel !== channel?.channel_id) return;
  const had = feedView.newAfter != null && feedWin.has('new');
  feedView.newAfter = null;
  feedView.pending = 0;
  markRead(true);
  if (had) renderFeed().catch(() => {});
  else syncFeedBars();
}
function nearBottom(feed = $('feed')) {
  // The feed window's run ends before the present: not at the end.
  return feedWin.atTail() && feed.scrollHeight - feed.scrollTop - feed.clientHeight < 48;
}
// Messages from others after the host's read marker. The unread bar counts
// these, not the session's NEW divider, so reading moves it on. Before the
// host's state arrives, they count from the session's NEW divider.
// From the feed window's description of every row of the channel, drawn or
// not (rc.3: { key, seq, at }), memoized per read and marker.
let unreadMemo = null;
function unreadRows() {
  const id = channel?.channel_id;
  if (id == null || feedWin.channel !== id) return [];
  const read = readMarker(id) ?? (feedView.channel === id ? feedView.newAfter : null);
  if (read == null) return [];
  if (unreadMemo?.rows === feedWin.rows && unreadMemo.read === read) return unreadMemo.list;
  const list = feedWin.rows.filter((r) => r.seq != null && !r.window && r.other && r.seq > read);
  unreadMemo = { rows: feedWin.rows, read, list };
  return list;
}
// Bars change only when what they say does: a scroll that changes nothing
// writes nothing (no layout forced by the next read, PERF-01).
function syncFeedBars() {
  const feed = $('feed');
  const unread = chatVisible() ? unreadRows() : [];
  const first = unread[0];
  let above = false;
  if (first) {
    const at = feedWin.find(first.key);
    const row = at != null && at >= feedWin.start ? feed.querySelector(':scope > [data-key="' + CSS.escape(first.key) + '"]') : null;
    above = at != null && (at < feedWin.start || (!!row && row.getBoundingClientRect().bottom < feed.getBoundingClientRect().top + 4));
  }
  if ($('unread-bar').hidden !== !above) $('unread-bar').hidden = !above;
  $('feed-wrap').classList.toggle('has-unread', above);
  if (above) {
    const n = unread.length;
    const said = n + '|' + first.at;
    if ($('unread-bar-text').dataset.said !== said) {
      $('unread-bar-text').dataset.said = said;
      $('unread-bar-text').replaceChildren(element('b', n + ' new message' + (n === 1 ? '' : 's')), document.createTextNode(' since ' + clock.format(Number(first.at) || 0)));
    }
  }
  const pending = feedView.pending > 0 && !nearBottom(feed);
  // In a search's context view (the host's window shown in this channel)
  // the way back to the present is always there, whatever rows the window
  // holds and wherever the feed is scrolled.
  const inContext = chatVisible() && contextWindow.open(channel?.channel_id);
  // The feed window drawn away from the present: the way back is there too.
  const away = chatVisible() && feedWin.channel === channel?.channel_id && !feedWin.atTail();
  const hide = !pending && !inContext && !away;
  if ($('jump-present').hidden !== hide) $('jump-present').hidden = hide;
  const text = pending ? feedView.pending + ' new message' + (feedView.pending === 1 ? '' : 's') : inContext ? 'Viewing a search result' : away ? 'Viewing older messages' : null;
  if (text != null && $('jump-present-text').textContent !== text) $('jump-present-text').textContent = text;
  if (currentLayout() === 'phone') positionMessageAction(feed.querySelector('[data-action-selected]'));
  if (unsentItems.length) updateUnsentNotice();
}
// To the first unread message, or the session's divider once all is read.
// One the feed window does not draw is drawn first (rc.3).
function jumpToNew() {
  const feed = $('feed');
  const first = unreadRows()[0];
  const key = first?.key ?? (feedWin.has('new') ? 'new' : null);
  if (key == null) return false;
  // The reader asked to go there: no row is held any more.
  feedHold = null;
  feedStuck = null;
  const go = () => {
    const target = feed.querySelector(':scope > [data-key="' + CSS.escape(key) + '"]');
    if (target) feed.scrollTop += target.getBoundingClientRect().top - feed.getBoundingClientRect().top - cssPx('--sp-10', 24);
  };
  if (feedWin.drawn(key)) go();
  else { feedWin.aim(key); renderFeed({ reuse: true }).then(go, () => {}); }
  return true;
}
$('unread-jump').onclick = jumpToNew;
$('unread-read').onclick = clearNew;
$('jump-present').onclick = async () => {
  if (contextWindow.any()) { await leaveContextWindow(); $('message').focus({ preventScroll: true }); return; }
  stickFeed(); feedView.pending = 0; markRead(true); syncFeedBars(); $('message').focus({ preventScroll: true });
};
// A search's window of older messages: back to the kept history, at its
// end (Esc, its Jump to present, the jump pill). Reading stays held, as
// WP4 holds it: what arrived while the window was shown is read by the
// next input, focus or arrival, not by going back.
async function leaveContextWindow() {
  if (!dismissContextWindow()) return;
  readHeld = true;
  await renderFeed().catch(() => {});
  stickFeed();
  feedPinned = true;
  syncFeedBars();
}
// The window goes because the reader left it (not because the host said
// its messages went): an editor open on one of its rows is set aside first,
// so its text is kept as a draft instead of reported as deleted.
function dismissContextWindow() {
  if (!contextWindow.any()) return contextWindow.drop();
  for (const editor of [...openEditors]) if (editor.inWindow()) editor.park();
  return contextWindow.drop();
}
function contextWindowBar() {
  const bar = element('div', '', 'feed-window');
  bar.setAttribute('role', 'note');
  const back = element('button', 'Jump to present', 'feed-window-btn');
  back.type = 'button';
  back.onclick = leaveContextWindow;
  bar.append(svgUse('search', 'xs'), element('span', 'Viewing older messages from the server. Newer ones follow.', 'feed-window-text'), back);
  return bar;
}

// The original of a reply: scroll to it and mark it briefly. The client keeps
// the channel's whole retained history, so a missing original was deleted,
// expired, or dropped by this device's history cache limit.
// Work package 6: a host with pins also answers `message_context`, so a
// message older than this device keeps (a pin, a pin row's Jump) is loaded
// from the host and shown in context; "no longer available" then means the
// host said not_found.
function jumpToMessage(seq, opener = document.activeElement, drawn = false) {
  const target = $('feed').querySelector('[data-seq="' + Number(seq) + '"]');
  // Kept here but outside the feed window's run: drawn first (rc.3).
  if (!target && !drawn && feedWin.has({ seq: Number(seq) })) {
    feedWin.aim({ seq: Number(seq) });
    feedHold = null;
    renderFeed({ reuse: true }).then(() => jumpToMessage(seq, opener, true), () => {});
    return;
  }
  if (!target && store && channelSupportsChat(channel)) { openMessageContext(Number(seq), opener); return; }
  if (target && opener?.closest?.('#pins-menu')) $('pins-menu').hidePopover();
  if (!target) {
    status('The original message is no longer available. It was deleted, expired, or is older than this device keeps.');
    return;
  }
  // The reader asked to go there (a click, or Enter on the reply): no row
  // is held any more.
  feedHold = null;
  markJumped(target, document.documentElement.dataset.motion !== 'off' && !matchMedia('(prefers-reduced-motion: reduce)').matches);
  target.focus({ preventScroll: true });
}
// A row the reader was taken to: centred, with a blue edge that fades.
function markJumped(target, smooth) {
  for (const row of $('feed').querySelectorAll('.is-jumped')) if (row !== target) row.classList.remove('is-jumped');
  target.scrollIntoView({ block: 'center', behavior: smooth ? 'smooth' : 'auto' });
  target.classList.remove('is-jumped');
  target.style.animationDelay = '';
  void target.offsetWidth;
  target.classList.add('is-jumped');
  target.jumpedAt = performance.now();
  clearTimeout(target.jumpTimer);
  target.jumpTimer = setTimeout(() => target.classList.remove('is-jumped'), 2400);
}
// A marked row drawn anew (an edit, a window row the cache brings back)
// keeps the mark for what is left of it, its fade where it was.
function carryJump(from, to) {
  if (!from?.classList.contains('is-jumped')) return;
  const gone = performance.now() - (from.jumpedAt ?? performance.now());
  if (gone >= 2400) return;
  clearTimeout(from.jumpTimer);
  to.classList.add('is-jumped');
  to.jumpedAt = from.jumpedAt;
  to.style.animationDelay = -gone + 'ms';
  to.jumpTimer = setTimeout(() => to.classList.remove('is-jumped'), 2400 - gone);
}
// Search shows a result in context (search.mjs): its channel opens (a
// voice room's chat too), the feed draws, and the row is centred and marked.
// Nothing is read: search covers the feed while open. The client keeps the
// channel's retained history; a row still missing after a sync is older than
// this device keeps, and the host's window around it is drawn
// (contextWindow). 'missing': not even that ('moved': the reader went
// elsewhere meanwhile, or another result was asked for: `live()` false).
// Each step that moves the feed runs only while this result is still the
// one wanted. A reply in a thread (`root`, work package 6) never shows in
// the feed: its root does, held where the reply would be, and the reply is
// there for the thread pane (kept, or in the host's window: its thread),
// which opens on it when the result is landed on (search's close).
async function showInFeed(c, seq, live = () => true, terms = [], root = null) {
  const target = settings?.channels?.find((x) => x.channel_id === c && x.accessible) || dmList.find((d) => d.channel_id === c);
  const current = store;
  if (!current || sessionLocked || !target || !channelSupportsChat(target) || revokedChannels.has(c) || lapsedChannels.has(c)) return 'gone';
  if (!live()) return 'moved';
  // A context request for a result asked for before is abandoned: its
  // record goes now, so it tracks no changes and its reply installs nothing.
  contextWindow.cancel();
  if (contextWindow.any() && !contextWindow.rowsFor(c).some((m) => m.seq === seq)) dismissContextWindow();
  if (channel?.channel_id !== c) selectChannel(target);
  if (target.kind === 'voice' && !voiceChatOpen) setVoiceChatOpen(true, false);
  const inThread = Number.isSafeInteger(root);
  const reply = () => threadData.channel === c && threadRepliesOf(root).some((m) => m.seq === seq);
  const row = () => {
    const at = $('feed').querySelector('[data-seq="' + Number(inThread ? root : seq) + '"]');
    return at && (!inThread || reply()) ? at : null;
  };
  const here = () => current === store && channel?.channel_id === c && !sessionLocked && live();
  // Each draw aims the feed window's run at the row (rc.3).
  const want = { seq: Number(inThread ? root : seq) };
  const draw = async () => {
    // A concurrent sync can supersede the read before it paints. Aim again
    // while this result is still wanted, just as when restoring a place.
    for (let attempt = 0; attempt < 4 && here(); attempt++) {
      const version = renderVersion + 1;
      feedWin.aim(want);
      await renderFeed();
      if (renderVersion === version || row()) break;
    }
  };
  await draw().catch(() => {});
  if (!row() && navigator.onLine && here()) {
    await current.syncOne(c).catch(() => {});
    if (here()) await draw().catch(() => {});
  }
  // The host's window around it, installed only if no change committed
  // since it was asked for touched its rows (else asked for again).
  for (let attempt = 0; attempt < 3 && !row() && navigator.onLine && here(); attempt++) {
    const got = await contextWindow.ask(c, seq, () => current.host('history', { op: 'context', channel_id: c, seq, before: 15, after: 15 }).catch(() => null),
      () => here() && !revokedChannels.has(c) && !lapsedChannels.has(c));
    if (got === 'dropped') break;
    if (got === 'installed') await draw().catch(() => {});
    if (got !== 'stale') break;
  }
  if (!here()) return 'moved';
  const found = row();
  if (!found) return 'missing';
  markJumped(found, false);
  feedPinned = nearBottom();
  // At the end of the feed: held (search covers it), not read later by the
  // scroll this caused.
  if (feedPinned) markRead();
  // The result keeps the place it was put at while what is around it
  // loads or is drawn again, until the reader moves (keepHeld).
  feedHold = { channel: c, key: found.dataset.key, message: found.feedMessage ?? null, fit: true, terms, offset: openOffset(found, terms) };
  keepHeld();
  syncFeedBars();
  // The bars may have changed the feed's height (keepHeld places it again
  // for every later change, through the feed's ResizeObserver).
  keepHeld();
  return 'shown';
}
// The result shown has new matching words (an edit, its refresh's marks):
// the hold places those, unless the reader has moved since (no hold).
function retargetShown(c, seq, terms) {
  const h = feedHold;
  if (!h?.fit || h.channel !== c || heldRow()?.dataset.seq !== String(seq)) return;
  h.terms = terms;
  keepHeld();
}
// Where a result opens in the feed: centred (markJumped) when it fits; one
// taller than the feed shows its top, or, when its first matching words
// (the search's terms, as drawn in the row) lie below what that shows, those
// words a third of the way down.
function openOffset(row, terms) {
  const feed = $('feed'), top = feed.getBoundingClientRect().top, box = row.getBoundingClientRect();
  const end = feedEnd(feed);
  return box.height <= end ? box.top - top : tallOffset(row, terms, box, end) ?? 0;
}
// Where the feed's rows end in it (above its bottom padding).
function feedEnd(feed) {
  return feed.clientHeight - (parseFloat(getComputedStyle(feed).paddingBottom) || 0);
}
// A result taller than the feed (`end` high, the row at `box`): its top, or
// its first matching words a third of the way down when they lie below
// that; null when it shows none of them (an edit took them out: the place
// stays until its refresh brings the new ones). Measured on the row as
// drawn now: keepHeld asks again whenever the feed or the row changes size.
function tallOffset(row, terms, box, end) {
  const hit = firstMatch(row, terms)?.getBoundingClientRect();
  if (!hit) return null;
  if (hit.bottom - box.top <= end) return 0;
  return Math.max(end - box.height, Math.min(0, Math.round(end / 3) - (hit.top - box.top)));
}
// A row's words as the host indexes them (src/mentions.rs `visible`): only
// the message's blocks (renderBlocks: not the author line, "(edited)",
// files, reactions or link previews) and in them no controls (a code
// block's language, Copy and fade); every spoiler, concealed or revealed
// here, is the host's mask (▒, which separates words), its words never
// matched or drawn; a block's ends and an image (a custom emoji) separate
// words too. The text, with each text node and where it starts in it.
const BODY_BLOCKS = '.post-main > :is(.post-text, .spoiler-block, .md-quote, .md-list, .md-table, .codew)';
const NOT_WORDS = '.edited, .code-bar, .fade, .md-check, button, [aria-hidden="true"]';
const TEXT_BLOCKS = 'p, li, pre, blockquote, div, ol, ul, th, td, summary, br, hr';
function rowWords(row) {
  const nodes = [];
  let text = '';
  const visit = (n) => {
    if (n.nodeType === Node.TEXT_NODE) { nodes.push([n, text.length]); text += n.data; return; }
    if (n.nodeType !== Node.ELEMENT_NODE || n.matches(NOT_WORDS)) return;
    if (n.matches('.spoiler')) { text += '\u2592'; return; }
    if (n.tagName === 'IMG') { text += ' '; return; }
    const block = n.matches(TEXT_BLOCKS);
    if (block) text += '\n';
    for (const c of n.childNodes) visit(c);
    if (block) text += '\n';
  };
  for (const b of row.querySelectorAll(BODY_BLOCKS)) visit(b);
  return { text, nodes };
}
// The first of `terms` (the host's marks) in the row's words, by the host's
// tokens (termSpans; feed placement only: a card draws the host's excerpt
// as it is, markLine), as a Range where it is drawn; null when none is. Any
// failure counts as none: the row shows its top.
function firstMatch(row, terms) {
  try {
    const { text, nodes } = rowWords(row);
    // The node and offset of position `i` (`last`: as the end of a range).
    const place = (i, last) => {
      for (const [n, at] of nodes) if (last ? i > at && i <= at + n.data.length : i >= at && i < at + n.data.length) return [n, i - at];
      return null;
    };
    for (const [a, b] of termSpans(text, terms)) {
      const from = place(a, false), to = place(b, true);
      if (!from || !to) continue;
      const range = document.createRange();
      range.setStart(...from);
      range.setEnd(...to);
      if (range.getBoundingClientRect().height) return range;
    }
  } catch { /* none: the top */ }
  return null;
}
// The first match in a code block or table wider than its box, out of sight:
// that block (only) scrolled sideways to put it a third of the way in.
function codeSideways(row, terms) {
  const range = firstMatch(row, terms);
  const at = range?.commonAncestorContainer;
  const pre = (at?.nodeType === Node.ELEMENT_NODE ? at : at?.parentElement)?.closest('pre.code, .md-table');
  if (!pre || !row.contains(pre) || pre.scrollWidth <= pre.clientWidth) return;
  const r = range.getBoundingClientRect(), p = pre.getBoundingClientRect();
  if (r.left >= p.left && r.right <= p.left + pre.clientWidth) return;
  pre.scrollLeft += Math.round(r.left - p.left - pre.clientWidth / 3);
}
// Where the reader is, for search's Esc: the channel, a voice room's chat,
// and the first row in view (or the end of the feed).
function feedPlace() {
  const feed = $('feed'), top = feed.getBoundingClientRect().top;
  const anchor = feedPinned ? null : [...feed.children].find((n) => n.getBoundingClientRect().bottom > top);
  return { channel: channel?.channel_id ?? null, voiceChat: voiceChatOpen, pinned: feedPinned, key: anchor?.dataset.key ?? null, offset: anchor ? anchor.getBoundingClientRect().top - top : 0 };
}
// Returns `settle`: the same place once more, for search to call as soon
// as its pane has gone (the feed's width changes with it, and so its rows'
// heights: the place was put back in the layout search had).
async function restoreFeedPlace(place) {
  const target = settings?.channels?.find((x) => x.channel_id === place.channel && x.accessible) || dmList.find((d) => d.channel_id === place.channel);
  // Back to the present: a window of older messages goes.
  dismissContextWindow();
  if (!store || sessionLocked || !target || revokedChannels.has(place.channel) || lapsedChannels.has(place.channel)) return null;
  if (channel?.channel_id !== place.channel) selectChannel(target);
  if (target.kind === 'voice' && voiceChatOpen !== place.voiceChat) setVoiceChatOpen(place.voiceChat, false);
  // Drawn before the place is looked for: a render a sync started meanwhile
  // supersedes this one, which then draws nothing, so draw once more.
  for (let i = 0; i < 4; i++) {
    const version = renderVersion + 1;
    // A place that is not the end: the feed window's run is drawn around it.
    if (!place.pinned && place.key) feedWin.aim(place.key);
    await renderFeed().catch(() => {});
    if (renderVersion === version || channel?.channel_id !== place.channel) break;
  }
  if (channel?.channel_id !== place.channel) return null;
  const feed = $('feed');
  for (const row of feed.querySelectorAll('.is-jumped')) row.classList.remove('is-jumped');
  const current = store;
  // True when the place is the end of the feed.
  const align = () => {
    const kept = place.key && [...feed.children].find((n) => n.dataset.key === place.key);
    if (place.pinned || !kept) { stickFeed(); feedPinned = nearBottom(); return true; }
    feedHold = { channel: place.channel, key: place.key, offset: place.offset };
    keepHeld();
    return false;
  };
  // Search closes right after this (its pane goes, the members pane comes
  // back). The feed can pass through a layout with nothing to scroll, and
  // that clamp's scroll event would unpin it before its resize re-pins it:
  // a place at the end is put back at its end once that frame's scroll
  // events have run. Only such a place: a row's place that merely looks
  // like the end in search's layout is put back by `settle`, not pinned.
  if (align()) requestAnimationFrame(() => { if (store && !sessionLocked && channel?.channel_id === place.channel) stickFeed(); });
  // Still covered by search: what arrived meanwhile is held, so closing
  // reads nothing by itself (the next input does).
  if (feedPinned) markRead();
  syncFeedBars();
  return () => { if (current === store && !sessionLocked && channel?.channel_id === place.channel) align(); };
}

// A reaction to the message `cid` as it is now (row actions).
function reactNow(cid, emoji) {
  const m = currentMessage(cid);
  if (m) react(m, emoji);
}

// The host's context for one message (message_context: up to five before
// and after), in a dialog over the channel: the device's feed holds its
// contiguous recent history only, so an older message is shown here rather
// than spliced into it. Closed, it keeps nothing (decision 11).
let contextAsk = 0, pendingContext = null;
// message_context, followed while a side was cut short for size (contract
// v3.7 `more_before` / `more_after`): ask again from that side's outermost
// message for the rest. The first reply decides not_found; a later one
// that fails just ends that side.
async function contextAround(current, c, seq, span) {
  const first = await current.host('history', { op: 'message_context', channel_id: c, seq, before: span, after: span });
  const bySeq = new Map((Array.isArray(first?.messages) ? first.messages : []).map((m) => [m.seq, m]));
  for (const side of [-1, 1]) {
    let more = side < 0 ? first?.more_before : first?.more_after;
    for (let guard = 0; more && guard < span; guard++) {
      const have = [...bySeq.keys()].filter((s) => (s - seq) * side > 0);
      const left = span - have.length;
      if (left <= 0 || !have.length) break;
      const edge = side < 0 ? Math.min(...have) : Math.max(...have);
      let r;
      try {
        r = await current.host('history', { op: 'message_context', channel_id: c, seq: edge, before: side < 0 ? left : 0, after: side < 0 ? 0 : left });
      } catch { break; }
      for (const m of Array.isArray(r?.messages) ? r.messages : []) if (Number.isSafeInteger(m?.seq)) bySeq.set(m.seq, m);
      more = side < 0 ? r?.more_before : r?.more_after;
    }
  }
  return { ...first, messages: [...bySeq.values()] };
}
async function openMessageContext(seq, opener) {
  const current = store, c = channel.channel_id, ask = ++contextAsk;
  const pending = pendingContext = { channel: c, gone: new Set() };
  status('Loading the message…');
  let reply;
  try {
    reply = await contextAround(current, c, seq, 5);
  } catch (err) {
    if (ask !== contextAsk || current !== store || channel?.channel_id !== c || sessionLocked) return;
    if (err?.message === 'not_found') {
      noteGone(c, { gone: new Map([[seq, { message_id: null, reason: null }]]) });
      status('That message is no longer available. It was deleted or expired.');
    }
    else if (err?.message === 'forbidden') status('You can no longer read that channel.');
    else status('Couldn’t load that message. Check your connection and try again.');
    return;
  } finally {
    if (pendingContext === pending) pendingContext = null;
  }
  if (ask !== contextAsk || current !== store || channel?.channel_id !== c || sessionLocked) return;
  if (pending.gone.has(seq)) { status('That message was removed while it was loading.'); return; }
  const rows = (Array.isArray(reply?.messages) ? reply.messages : []).filter((m) => Number.isSafeInteger(m?.seq) && !pending.gone.has(m.seq) && !isThreadReply(m) && (m.seq === seq || !quietRow(m))).sort((a, b) => a.seq - b.seq);
  if (!rows.some((m) => m.seq === seq)) { status('Couldn’t load that message. The server returned an incomplete response.'); return; }
  status('');
  const dialog = $('context-dialog'), list = $('context-list');
  list.setAttribute('aria-live', 'off');
  $('context-heading').textContent = 'Message in ' + channelLabel(channelById(c));
  dialog.channelId = c;
  dialog.opener = opener;
  list.replaceChildren(...rows.map((m, i) => {
    const row = m.kind ? eventRow(m, true) : messageRow(m, { cont: i > 0 && continuesGroup(rows[i - 1], m), bare: true });
    if (m.seq === seq) { row.classList.add('is-jumped'); row.tabIndex = -1; row.setAttribute('aria-current', 'true'); }
    return row;
  }));
  if (opener?.closest?.('#pins-menu')) $('pins-menu').hidePopover();
  if (!dialog.open) dialog.showModal();
  const target = list.querySelector('[aria-current="true"]');
  target?.scrollIntoView({ block: 'center' });
  target?.focus({ preventScroll: true });
}
function closeMessageContext() {
  contextAsk++;
  pendingContext = null;
  if ($('context-dialog').open) $('context-dialog').close();
  $('context-list').replaceChildren();
}
$('context-close').onclick = closeMessageContext;
$('context-dialog').addEventListener('close', () => {
  const dialog = $('context-dialog');
  $('context-list').replaceChildren();
  dialog.channelId = null;
  const usable = (el) => !!el && el.isConnected && !el.closest('[inert], [hidden]') && el.checkVisibility?.() !== false;
  const back = [dialog.opener, $('head-pins'), $('message')].find(usable);
  dialog.opener = null;
  back?.focus({ preventScroll: true });
});
async function react(msg, emoji) {
  const current = store, selected = channel;
  if (!current || !selected || sessionLocked) return;
  try {
    await current.host('history', { op: 'toggle_reaction', channel_id: selected.channel_id, message_id: msg.message_id, emoji });
    await current.syncOne(selected.channel_id);
  } catch (err) { handleError(err, current); }
}
// design: confirm, undo, notice (W242). Deleting your own message hides it
// at once and queues it in the offline outbox for 5 seconds with Undo.
// Moderators deleting someone else's message keep the confirmation dialog.
// Shift+Delete (or Shift+Click) deletes at once without Undo or a question.
const pendingDeleteIdsByChannel = new Map();
let deleteUndoStack = [];
let deleteUndoTimer = 0;
let deleteToastBox = null;

function announceLive(text) {
  const el = $('copy-status');
  if (!el) return;
  el.textContent = '';
  requestAnimationFrame(() => { if (el) el.textContent = text; });
}

function clearDeleteUndoUI() {
  clearTimeout(deleteUndoTimer);
  deleteUndoTimer = 0;
  deleteUndoStack = [];
  pendingDeleteIdsByChannel.clear();
  if (deleteToastBox) {
    deleteToastBox.remove();
    deleteToastBox = null;
  }
  document.querySelector('.stream-toast[data-kind="delete"]')?.remove();
}

function deleteUndoTitle() {
  if (deleteUndoStack.length > 1) return deleteUndoStack.length + ' messages deleted';
  const only = deleteUndoStack[0];
  return only?.replies > 0 ? 'Message and ' + replyCount(only.replies) + ' deleted' : 'Message deleted';
}

function focusAfterDelete(fallbackKey, inThread = false) {
  const list = inThread ? $('thread-list') : $('feed');
  const usable = (el) => !!el && el.isConnected && !el.closest('[inert], [hidden]') && el.checkVisibility?.() !== false;
  const target = (fallbackKey && list?.querySelector(`:scope > [data-key="${CSS.escape(fallbackKey)}"]`))
    || list?.querySelector('.post[tabindex="0"]')
    || [...(list?.querySelectorAll('.post') || [])].pop()
    || (inThread ? $('thread-message') : $('message'));
  if (usable(target)) target.focus({ preventScroll: true });
}

function syncDeleteUndoToast(pendingDeletes = []) {
  pendingDeleteIdsByChannel.clear();
  for (const item of pendingDeletes) {
    let set = pendingDeleteIdsByChannel.get(item.c);
    if (!set) pendingDeleteIdsByChannel.set(item.c, (set = new Set()));
    set.add(item.message_id);
  }
  const nowMs = Date.now();
  const byId = new Map(pendingDeletes.map((o) => [o.id, o]));
  deleteUndoStack = deleteUndoStack.filter((entry) => {
    const live = byId.get(entry.id);
    return !!live && (live.send_at ?? 0) > nowMs;
  });
  for (const item of pendingDeletes) {
    if ((item.send_at ?? 0) <= nowMs) continue;
    if (!deleteUndoStack.some((e) => e.id === item.id)) {
      deleteUndoStack.push({
        id: item.id,
        channel: item.c,
        message_id: item.message_id,
        seq: item.seq ?? null,
        replies: 0,
        created: item.created ?? nowMs,
        send_at: item.send_at,
      });
    }
  }
  deleteUndoStack.sort((a, b) => (a.created - b.created) || (a.send_at - b.send_at));
  clearTimeout(deleteUndoTimer);
  deleteUndoTimer = 0;
  if (!deleteUndoStack.length) {
    if (deleteToastBox) {
      const hadFocus = deleteToastBox.contains(document.activeElement);
      deleteToastBox.remove();
      deleteToastBox = null;
      if (hadFocus && !sessionLocked) focusAfterDelete(null, false);
    }
    return;
  }
  const title = deleteUndoTitle();
  if (deleteToastBox?.isConnected) {
    const label = deleteToastBox.querySelector('b');
    if (label && label.textContent !== title) label.textContent = title;
    deleteToastBox.setAttribute('aria-label', title);
  } else {
    deleteToastBox = toast('delete', title, '', 'Undo', () => undoLatestDelete(), { persistent: true, iconName: 'trash' });
    deleteToastBox.setAttribute('role', 'status');
    deleteToastBox.setAttribute('aria-live', 'polite');
  }
  const nextExpiry = Math.min(...deleteUndoStack.map((e) => e.send_at));
  deleteUndoTimer = setTimeout(() => {
    deleteUndoTimer = 0;
    const current = store;
    if (!current || sessionLocked) { clearDeleteUndoUI(); return; }
    current.outbox().then((items) => {
      if (store !== current || sessionLocked) return;
      syncDeleteUndoToast(items.filter((o) => o.kind === 'delete'));
    }).catch(() => {});
  }, Math.max(0, nextExpiry - nowMs) + 20);
}

async function undoLatestDelete() {
  const current = store;
  const entry = deleteUndoStack.at(-1);
  if (!current || !entry || sessionLocked) return;
  const hadFocus = !!deleteToastBox?.contains(document.activeElement);
  let res;
  try {
    res = await current.undoDelete(entry.id);
  } catch (err) {
    handleError(err, current);
    return;
  }
  if (store !== current || sessionLocked) return;
  deleteUndoStack = deleteUndoStack.filter((e) => e.id !== entry.id);
  if (!res?.undone) {
    const items = await current.outbox().catch(() => []);
    if (store === current) syncDeleteUndoToast(items.filter((o) => o.kind === 'delete'));
    status('That message was already deleted.');
    return;
  }
  if (entry.replyTo && !replyingTo && channel?.channel_id === entry.channel) setReply(entry.replyTo);
  await renderFeed();
  if (store !== current || sessionLocked) return;
  if (channel?.channel_id === entry.channel) {
    const feed = $('feed');
    if (entry.feedPinned) stickFeed();
    else if (typeof entry.feedScrollTop === 'number') {
      feedStuck = null;
      feed.scrollTop = entry.feedScrollTop;
      feedPinned = false;
      syncFeedBars();
    }
    if (entry.wasThreadOpen && entry.seq != null && threadView.root !== entry.seq) {
      openThread(entry.seq);
      if (typeof entry.threadScrollTop === 'number') $('thread-list').scrollTop = entry.threadScrollTop;
    } else if (entry.inThread && threadView.channel === entry.channel && threadView.root === entry.threadRoot && typeof entry.threadScrollTop === 'number') {
      $('thread-list').scrollTop = entry.threadScrollTop;
    }
  }
  if (hadFocus) {
    if (deleteUndoStack.length && deleteToastBox?.isConnected) {
      deleteToastBox.querySelector('button')?.focus({ preventScroll: true });
    } else {
      const restored = feedRowFor(contentId(entry.channel, { message_id: entry.message_id }));
      if (restored?.isConnected) restored.focus({ preventScroll: true });
      else focusAfterDelete(null, !!entry.inThread);
    }
  }
  announceLive('Message restored.');
}

async function queueOwnDelete(msg, cid, opener, { delayMs = DELETE_UNDO_MS } = {}) {
  const current = store, selected = channel;
  if (!current || !selected || sessionLocked || msg?.message_id == null) return;
  const chId = selected.channel_id;
  const replies = canHaveThread(msg) ? threadSummary(msg, threadData.replies.get(msg.seq) || [])?.count || 0 : 0;
  const feed = $('feed');
  const row = feedRowFor(cid);
  const inThread = !!row?.closest('#thread-list') || isThreadReply(msg);
  const list = inThread ? $('thread-list') : feed;
  const posts = [...(list?.querySelectorAll('.post') || [])];
  const at = row ? posts.indexOf(row) : -1;
  const fallbackRow = at >= 0 ? (posts[at + 1] || posts[at - 1]) : null;
  const fallbackKey = fallbackRow?.closest('#feed > [data-key], #thread-list > [data-key]')?.dataset.key ?? null;
  const hadRowFocus = !!row && (row.contains(document.activeElement) || opener === row || !!opener?.closest?.('.post') === true);
  const wasThreadOpen = canHaveThread(msg) && threadView.channel === chId && threadView.root === msg.seq;
  const savedFeedScrollTop = feed.scrollTop;
  const savedFeedPinned = feedPinned;
  const savedThreadScrollTop = $('thread-list').scrollTop;
  // Close any open inline edit on this message so deleting your own message
  // does not surface a "message was deleted" edit-recovery banner.
  for (const editor of [...openEditors]) {
    if (editor.channel === chId && editor.messageId === msg.message_id) editor.close();
  }
  editDrafts.delete(editKey(chId, msg.message_id));
  const replyTo = replyingTo?.seq === msg.seq ? replyingTo : null;
  if (replyTo) setReply(null);
  try {
    const { id, send_at } = await current.queueDelete(chId, msg.message_id, {
      seq: msg.seq,
      thread_root_seq: msg.thread_root_seq ?? null,
      delayMs,
    });
    if (store !== current) return;
    if (delayMs > 0) {
      deleteUndoStack = deleteUndoStack.filter((e) => e.id !== id);
      deleteUndoStack.push({
        id,
        channel: chId,
        message_id: msg.message_id,
        seq: msg.seq,
        replies,
        created: Date.now(),
        send_at,
        feedScrollTop: savedFeedScrollTop,
        feedPinned: savedFeedPinned,
        inThread,
        threadRoot: msg.thread_root_seq ?? threadView.root,
        threadScrollTop: savedThreadScrollTop,
        wasThreadOpen,
        replyTo,
      });
    } else {
      deleteUndoStack = deleteUndoStack.filter((e) => e.id !== id);
    }
    if (wasThreadOpen) closeThread({ focus: false });
    await renderFeed();
    if (store !== current) return;
    if (hadRowFocus || document.activeElement === document.body) focusAfterDelete(fallbackKey, inThread);
  } catch (err) {
    handleError(err, current);
  }
}

function confirmDelete(cid, opener, skip = false) {
  const msg = currentMessage(cid);
  if (!msg || msg.message_id == null || sessionLocked) return;
  const isOwn = msg.author_id === settings?.me?.member_id;
  if (skip) {
    if (isOwn) queueOwnDelete(msg, cid, opener, { delayMs: 0 });
    else deleteMessage(msg);
    return;
  }
  if (isOwn) {
    queueOwnDelete(msg, cid, opener, { delayMs: DELETE_UNDO_MS });
    return;
  }
  const dialog = $('delete-dialog');
  if (dialog.open) dialog.close();
  dialog.cid = cid;
  dialog.channel = channel?.channel_id;
  dialog.opener = opener;
  const files = (msg.attachments || []).length;
  const text = excerpt(parseMarkdown(msg.body || ''), 140);
  $('delete-preview').textContent = text || (files ? (files === 1 ? '1 attachment' : files + ' attachments') : '…');
  const replies = canHaveThread(msg) ? threadSummary(msg, threadData.replies.get(msg.seq) || [])?.count || 0 : 0;
  $('delete-lead').textContent = (replies ? 'Its ' + replyCount(replies) + ' will go too. ' : '') + 'It’s deleted for everyone and can’t be undone.';
  dialog.unwatch?.();
  dialog.unwatch = onMessageContent(cid, () => { if (dialog.open) dialog.close(); });
  dialog.showModal();
  $('delete-cancel').focus();
}
$('delete-cancel').onclick = () => $('delete-dialog').close();
$('delete-confirm').onclick = () => {
  const dialog = $('delete-dialog');
  // Only the message asked about, in the channel it was asked in.
  const msg = dialog.channel === channel?.channel_id ? currentMessage(dialog.cid) : null;
  dialog.opener = null;
  dialog.close();
  if (msg) deleteMessage(msg);
};
$('delete-dialog').addEventListener('close', () => {
  const dialog = $('delete-dialog');
  dialog.unwatch?.();
  dialog.unwatch = null;
  dialog.cid = dialog.channel = null;
  // The question keeps no copy of the message once it closes.
  $('delete-preview').textContent = '';
  $('delete-lead').textContent = '';
  const usable = (el) => !!el && el.isConnected && !el.closest('[inert], [hidden]') && el.checkVisibility?.() !== false;
  const back = [dialog.opener, $('message')].find(usable);
  dialog.opener = null;
  back?.focus({ preventScroll: true });
});
async function deleteMessage(msg) {
  const current = store, selected = channel;
  if (!current || !selected) return;
  try {
    await current.host('history', { op: 'delete_message', channel_id: selected.channel_id, message_id: msg.message_id });
    await current.syncOne(selected.channel_id);
  } catch (err) { handleError(err, current); }
}
// Open inline editors ({ channel, close, park }), for the channel and
// session teardowns.
const openEditors = new Set();
// Changed inline edits set aside when their channel leaves the screen, by
// profile, channel and message (editKey → { text, base }): the editor opens
// again with the text when the row is drawn again (reopenEdits).
const editDrafts = new Map();
const editKey = (c, id) => store?.p + ':' + c + ':' + id;
// Edits whose message went (deleted elsewhere, or gone while its channel
// was away): the text stays, in a notice above the composer with Copy and
// Dismiss, until dismissed, its channel's access goes or the session ends.
const recoveredEdits = new Map();
function recoverEdit(key, c, text) {
  editDrafts.delete(key);
  recoveredEdits.set(key, { channel: c, text });
  drawRecoveredEdits();
}
function drawRecoveredEdits() {
  const box = $('edit-recovery');
  box.replaceChildren(...[...recoveredEdits].map(([key, { text }]) => {
    const item = element('div', '', 'edit-recovery-item');
    const copy = element('button', 'Copy', 'btn ghost');
    copy.type = 'button';
    copy.onclick = () => navigator.clipboard?.writeText(text).then(() => { copy.textContent = 'Copied'; }, () => {});
    const dismiss = element('button', 'Dismiss', 'btn ghost');
    dismiss.type = 'button';
    dismiss.onclick = () => {
      recoveredEdits.delete(key);
      drawRecoveredEdits();
    };
    item.append(element('span', 'The message you were editing was deleted. Your edit:', 'edit-recovery-label'), element('span', text, 'edit-recovery-text'), copy, dismiss);
    return item;
  }));
  box.hidden = !recoveredEdits.size;
}
// After the channel on screen is drawn: each edit set aside there opens
// again on its row, or, its message gone, becomes a recovered edit. An edit
// set aside from a search's window of older messages (`draft.window`) is of
// a message this device does not keep: not drawn is not gone. It opens
// again if a window shows the message, and is recovered only on the host's
// word that it went (windowDraftsSynced).
function reopenEdits(c, messages, older = []) {
  const here = editKey(c, '');
  for (const [key, draft] of [...editDrafts]) {
    if (!key.startsWith(here)) continue;
    const id = key.slice(here.length);
    const kept = messages.find((m) => String(m.message_id) === id);
    const shown = kept || older.find((m) => String(m.message_id) === id);
    // A reply in the open thread is drawn in the thread pane (work package 6).
    const row = shown && ($('feed').querySelector(`:scope > [data-key="${(kept ? '' : 'w:') + rowKey(shown)}"]`) ||
      (kept && $('thread-list').querySelector(`:scope > [data-key="${rowKey(shown)}"]`)));
    if (!shown) { if (!draft.window) recoverEdit(key, c, draft.text); }
    else if (row) editMessage(shown, row, draft);
  }
}
// The host's word on channel `c`'s rows (a 'synced'): an edit set aside
// from a window whose message was deleted or expired there is recovered.
function windowDraftsSynced(c, { host = null, complete = false } = {}) {
  const here = editKey(c, '');
  for (const [key, draft] of [...editDrafts]) {
    if (!draft.window || !key.startsWith(here)) continue;
    const told = host?.has(draft.seq) ? host.get(draft.seq) : undefined;
    const gone = told === undefined ? complete : !told || String(told.message_id) !== key.slice(here.length) || !!told.kind;
    if (gone) recoverEdit(key, c, draft.text);
  }
}
// The messages the feed draws now (kept and window rows), by content id:
// what a row's actions act on when used (renderFeed; the content signal
// keeps it current between renders).
let drawnMessages = new Map();
const currentMessage = (cid) => (cid ? drawnMessages.get(cid) ?? null : null);
// The newest message of yours in the channel opens in its editor; false
// when there is none. The feed draws a window of a long channel (rc.3
// PERF-01): when that message is not drawn, the window moves to it first.
function editLastOwn() {
  const me = settings?.me?.member_id;
  const c = channel?.channel_id;
  if (me == null || sessionLocked || c == null || threadData.channel !== c || threadData.locked) return false;
  let m = null;
  for (let i = threadData.feed.length - 1; i >= 0 && !m; i--) {
    const x = threadData.feed[i];
    if (x.author_id === me && !x.kind && x.message_id != null && !isThreadReply(x)) m = x;
  }
  if (!m) return false;
  const key = rowKey(m);
  const rowNow = () => $('feed').querySelector(':scope > [data-key="' + CSS.escape(key) + '"]');
  const open = (row) => {
    row.scrollIntoView({ block: 'nearest' });
    editMessage(m, row);
    return !!row.querySelector('.inline-edit-form');
  };
  const row = rowNow();
  if (row) return open(row);
  if (!feedWin.has(key)) return false;
  feedWin.aim(key);
  renderFeed({ reuse: true }).then(() => {
    const drawn = rowNow();
    if (drawn && channel?.channel_id === c) open(drawn);
  }, () => {});
  return true;
}
// Inline edit with visible Save and Cancel. The open editor holds its row:
// feed updates leave it (and its text and focus) alone until it closes.
// `draft`: an edit set aside (editDrafts), opened again without focus.
function editMessage(msg, row, draft = null) {
  if (sessionLocked) return;
  const main = row.querySelector('.post-main');
  if (!main || main.querySelector('.inline-edit-form')) return;
  const key = editKey(channel?.channel_id, msg.message_id);
  editDrafts.delete(key);
  const form = document.createElement('form');
  form.className = 'inline-edit-form';
  const input = document.createElement('textarea');
  input.rows = Math.min(8, (draft?.text ?? msg.body ?? '').split('\n').length);
  growText(input);
  input.value = draft ? draft.text : msg.body || '';
  input.maxLength = 32768;
  input.setAttribute('aria-label', 'Edit message');
  input.setAttribute('aria-keyshortcuts', FORMATTING.map(x => ariaKeys(x.keys)).join(' '));
  const hint = element('small', '', 'edit-hint');
  const editTouch = matchMedia('(pointer: coarse)');
  // Keep the action row visible when the editor grows or a soft keyboard
  // reduces the feed height. Never scroll a draft parked in the background.
  const editorSize = new ResizeObserver(() => {
    if ((!editTouch.matches && currentLayout() !== 'phone') || !form.contains(document.activeElement)) return;
    const list = form.closest('#feed, #thread-list');
    if (!list) return;
    const pane = list.getBoundingClientRect();
    const controls = actions.getBoundingClientRect();
    if (controls.bottom > pane.bottom) list.scrollTop += controls.bottom - pane.bottom + cssPx('--sp-2', 4);
  });
  const syncReturn = () => {
    input.enterKeyHint = editTouch.matches ? 'enter' : 'done';
    const key = editTouch.matches ? keyLabel('Mod+Enter') : 'Enter';
    hint.replaceChildren(element('span', 'Esc', 'kbd'), document.createTextNode(' cancel · '), element('span', key, 'kbd'), document.createTextNode(' save'));
  };
  syncReturn();
  editTouch.addEventListener('change', syncReturn);
  const cancel = element('button', 'Cancel', 'btn ghost');
  cancel.type = 'button';
  const save = element('button', 'Save', 'btn btn-accent');
  save.type = 'submit';
  const actions = element('div', '', 'edit-actions');
  actions.append(hint, cancel, save);
  // Untouched, the editor follows its message: a change made elsewhere (an
  // edit, a spoiler, a delete) closes it, so it never shows a body the
  // message no longer has. Once the user has changed the text it is their
  // draft: it stays, and says the message changed.
  const notice = element('p', '', 'edit-notice');
  notice.hidden = true;
  notice.setAttribute('role', 'status');
  // The body the text is measured against: the message's, then the last
  // one saved from this editor.
  let base = draft ? draft.base : msg.body || '';
  // The body of the save that is out (null when none). The message coming
  // back with it is this editor's own save, whether its update (the chat
  // event's sync) or the host's reply arrives first.
  let pending = null;
  // A save of `body` landed: the editor closes if it shows just that, and
  // otherwise keeps the newer text, marked unsaved.
  const saved = (body) => {
    base = body;
    if (closed) return;
    if (input.value === body) { close(); return; }
    form.classList.add('is-dirty');
    notice.textContent = 'An earlier version was saved. Your latest changes are not saved yet.';
    notice.hidden = false;
  };
  input.addEventListener('input', () => form.classList.toggle('is-dirty', input.value !== base));
  const unwatch = channel ? onMessageContent(contentId(channel.channel_id, msg), (next) => {
    const body = next ? next.body || '' : null;
    // What the editor already measures against (or only its bytes went:
    // the cache budget).
    if (body === base) return;
    // Its own save, its update ahead of the host's reply.
    if (body != null && body === pending) { saved(body); return; }
    // Untouched, it follows the message.
    if (input.value === base) { close(); return; }
    // Deleted: its row goes, the changed text stays (a recovered edit).
    if (!next) {
      const text = input.value, c = entry.channel;
      close();
      recoverEdit(key, c, text);
      return;
    }
    notice.textContent = 'This message was changed elsewhere since you started editing.';
    notice.hidden = false;
  }) : null;
  // Set aside while away, the message changed meanwhile.
  if (draft) {
    form.classList.toggle('is-dirty', input.value !== base);
    if ((msg.body || '') !== base) {
      notice.textContent = 'This message was changed elsewhere since you started editing.';
      notice.hidden = false;
    }
  }
  let closed = false;
  const close = () => {
    if (closed) return;
    closed = true;
    openEditors.delete(entry);
    editorSize.disconnect();
    editTouch.removeEventListener('change', syncReturn);
    unwatch?.();
    const hadFocus = form.contains(document.activeElement);
    // The row it sits in now (a content change rebuilds it around the form).
    const home = form.closest('#feed > [data-key], #thread-list > [data-key]') || row;
    form.remove();
    if (hadFocus && home.isConnected) home.focus({ preventScroll: true });
    // Catch up on anything the open editor held back.
    renderFeed().catch(() => {});
  };
  cancel.onclick = close;
  input.onkeydown = (e) => {
    if (composing(e)) return;
    // Esc closes the editor, unless something open over the feed takes it.
    if (e.key === 'Escape' && overlayOpen()) return;
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(); }
    else if (e.key === 'Enter' && !e.shiftKey && (!editTouch.matches || e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      if (!e.repeat) form.requestSubmit();
    }
  };
  // The author edits the source: spoilers show as written (owner ruling).
  if (hasSpoiler(parseMarkdown(msg.body || ''))) form.append(element('p', 'Spoilers are shown as source while editing.', 'edit-note'));
  form.append(input, notice, actions);
  // Its channel leaves the screen, or the window of older messages it is
  // in goes (`window`: the message is not kept here): changed text is set
  // aside, not lost.
  const park = () => {
    const text = input.value, was = base;
    const window = !!form.closest('[data-window]');
    close();
    if (text !== was) editDrafts.set(key, { text, base: was, ...(window ? { window, seq: msg.seq } : {}) });
  };
  const entry = { channel: channel?.channel_id ?? null, messageId: msg.message_id, close, park, inWindow: () => !!form.closest('[data-window]'), form };
  openEditors.add(entry);
  // One save at a time: Save or Enter while one is out does nothing. Text
  // typed while it is out is not what was saved: the editor stays open with
  // it, marked unsaved.
  let saving = false;
  form.onsubmit = async (ev) => {
    ev.preventDefault();
    if (saving) return;
    const nextBody = input.value;
    if (!nextBody.trim() || nextBody === base) { close(); return; }
    const current = store, selected = channel;
    saving = true;
    pending = nextBody;
    save.disabled = true;
    form.setAttribute('aria-busy', 'true');
    try {
      await current.host('history', { op: 'edit_message', channel_id: selected.channel_id, message_id: msg.message_id, body: nextBody });
      // Unless its update came first and was taken as this save. Text typed
      // on is marked unsaved at once; an editor that closes on this save
      // waits for its update, since the row it leaves is drawn from storage
      // (closing first showed the old text until the sync).
      const closes = input.value === nextBody;
      if (base !== nextBody && !closes) saved(nextBody);
      try {
        await current.syncOne(selected.channel_id);
      } finally {
        if (base !== nextBody) saved(nextBody);
      }
    } catch (err) {
      handleError(err, current);
    } finally {
      pending = null;
      saving = false;
      save.disabled = false;
      form.removeAttribute('aria-busy');
    }
  };
  main.append(form);
  editorSize.observe(form);
  const list = form.closest('#feed, #thread-list');
  if (list) editorSize.observe(list);
  if (draft) return;
  input.focus();
  input.setSelectionRange(input.value.length, input.value.length);
}

// More (⋯): reactions, reply, edit and delete, with copy text. The same menu
// opens from the hover toolbar and from the touch ⋯ button. Its actions act
// on the message as it is when used (`cid`: found again by id), never as it
// was when the menu opened.
// `at`: opened at the pointer (the row's context menu).
function openMessageMenu(cid, anchor, at = null) {
  const menu = $('message-menu');
  const msg = currentMessage(cid);
  if (sessionLocked || !msg) return;
  if (menu.matches(':popover-open')) {
    const was = surfaceOpener(menu);
    menu.hidePopover();
    if (was === anchor) return;
  }
  menu.channelId = channel?.channel_id ?? null;
  // When the message's content changes the menu closes (focus back on More,
  // as drawn now).
  menu.unwatch?.();
  menu.unwatch = onMessageContent(cid, () => { if (menu.matches(':popover-open')) closeMessageMenu(); });
  const isOwn = msg.author_id === settings?.me?.member_id;
  const isMod = canManageMessages(channel);
  // Reactions and edits post: not where this member can't send.
  const muted = !!sendBlocked(channel);
  const phone = currentLayout() === 'phone';
  if (phone) selectPhoneMessage(anchor.closest('#feed > .post'));
  // `run(m, opener)`: the message now, and the control that opened the menu
  // as drawn now.
  // `popup`: the kind of surface the item opens (it says so).
  const item = (symbol, label, run, danger = false, popup = null) => {
    const b = element('button', '', 'menu-item' + (danger ? ' danger' : ''));
    b.type = 'button';
    b.setAttribute('role', 'menuitem');
    if (popup) b.setAttribute('aria-haspopup', popup);
    b.append(svgUse(symbol, 's'), element('span', label));
    b.onclick = (e) => {
      const opener = surfaceOpener(menu);
      menu.hidePopover();
      const m = currentMessage(cid);
      if (!m) return;
      // A surface it opens for the menu's trigger is a handoff.
      handingOff = opener;
      try { run(m, opener, e); } finally { handingOff = null; }
    };
    return b;
  };
  const items = muted ? [] : [item('smile', 'Add reaction', (m, opener) => openEmojiPicker(opener ?? anchor, (picked) => reactNow(cid, picked), cid), false, 'dialog')];
  // A reply in a thread answers the thread, not one message (one level).
  if (!msg.kind && !isThreadReply(msg)) items.push(item('reply', 'Reply', (m) => setReply(m)));
  const edit = isOwn && !msg.kind && !muted ? item('edit', 'Edit message', m => {
    const row = feedRowFor(cid);
    if (row && m.author_id === settings?.me?.member_id && !sendBlocked(channel)) editMessage(m, row);
  }) : null;
  if (edit && !phone) items.push(edit);
  // Threads and pins (work package 6).
  const replies = canHaveThread(msg) ? threadSummary(msg, threadData.replies.get(msg.seq) || [])?.count || 0 : 0;
  if (canHaveThread(msg)) items.push(item('thread', replies ? 'Open thread' : 'Start thread', (m, opener) => openThread(m.seq, opener ?? anchor)));
  const shortcutCount = items.length;
  if (edit && phone) items.push(edit);
  const author = members.get(msg.author_id) || (isOwn ? myName() : 'Former member');
  if (phone && profiles.has(msg.author_id)) {
    items.push(item('user', 'View ' + author + '’s profile', (m, opener) => openMemberCard(m.author_id, opener ?? anchor), false, 'dialog'));
  }
  // What the message shows: an unrevealed spoiler copies as its placeholder.
  items.push(item('copy', 'Copy text', (m) => copyText(visibleText(parseMarkdown(m.body || '')))));
  items.push(item('link', 'Copy link', (m) => copyText(messageLink(cidChannel(cid), m))));
  if (canPinMessage(msg) && canPin(settings?.me, channel, managesMessages(channel))) items.push(item('pin', msg.pinned ? 'Unpin message' : 'Pin message', (m) => setPinned(m, !m.pinned)));
  if (isOwn || isMod) {
    items.push(Object.assign(element('div', '', 'menu-sep'), { role: 'separator' }));
    // A thread goes with its first message (the host deletes its replies).
    items.push(item('trash', replies ? 'Delete message and ' + replyCount(replies) : 'Delete message', (m, opener, e) => confirmDelete(cid, opener ?? anchor, !!e?.shiftKey), true, isOwn ? null : 'dialog'));
  }
  if (phone) {
    const header = element('div', '', 'message-sheet-head');
    const identity = element('div', '');
    identity.append(element('strong', author), element('span', visibleText(parseMarkdown(msg.body || '')).trim() || replyPreview(msg)));
    const close = element('button', '', 'ib');
    close.type = 'button';
    close.setAttribute('aria-label', 'Close message actions');
    close.setAttribute('role', 'menuitem');
    close.append(svgUse('x', 's'));
    close.onclick = closeMessageMenu;
    header.append(identity, close);
    const list = element('div', '', 'message-sheet-list');
    if (shortcutCount >= 2) {
      const shortcuts = element('div', '', 'message-shortcuts');
      for (const b of items.splice(0, shortcutCount)) {
        const label = b.textContent;
        b.setAttribute('aria-label', label);
        b.querySelector('span').textContent = label === 'Add reaction' ? 'React' : label === 'Reply' ? 'Reply' : 'Thread';
        shortcuts.append(b);
      }
      list.append(shortcuts);
    }
    list.append(...items);
    menu.replaceChildren(header, list);
    menu.style.removeProperty('left');
    menu.style.removeProperty('top');
  } else menu.replaceChildren(...items);
  surfaceOpened(menu, anchor);
  showFrom(menu, anchor);
  menu.placeAgain = null;
  if (phone) {
    menu.querySelector('.menu-item')?.focus({ preventScroll: true });
    return;
  }
  if (at) { placeMenuAt(menu, anchor, at); menu.querySelector('button')?.focus(); return; }
  // Under its ⋯ (above where there is no room), and again there when the
  // layout moves it.
  menu.placeAgain = () => {
    if (!anchor.isConnected || !anchor.checkVisibility?.()) return;
    const r = anchor.getBoundingClientRect();
    const edge = cssPx('--pop-edge', 8);
    menu.style.left = Math.max(edge, Math.min(r.right - menu.offsetWidth, innerWidth - menu.offsetWidth - edge)) + 'px';
    const below = r.bottom + cssPx('--pop-gap', 6);
    menu.style.top = (below + menu.offsetHeight > innerHeight - edge ? r.top - menu.offsetHeight - cssPx('--pop-gap', 6) : below) + 'px';
  };
  menu.placeAgain();
  menu.querySelector('button')?.focus();
}
// A closed menu keeps nothing: its buttons, anchor, channel and content
// subscription go in the step that closes it (however it closes: an
// action, Esc, a click outside, its message changing or going, a channel
// or session teardown). Focus returns to the button that opened it, unless
// an action moved focus somewhere on purpose (the editor, the emoji picker).
function clearMessageMenu() {
  const menu = $('message-menu');
  menu.unwatch?.();
  menu.unwatch = null;
  menu.channelId = null;
  menu.replaceChildren();
}
// The member directory changed this member's rank: the open More menu
// (Delete is offered by rank) closes; reopened, it offers the new rank's.
// Settings pages follow the rank on their own (Settings.refreshScope).
function permissionsChanged() {
  closeMessageMenu();
}
function closeMessageMenu() {
  const menu = $('message-menu');
  if (menu.matches(':popover-open')) menu.hidePopover();
  else clearMessageMenu();
}
$('message-menu').addEventListener('beforetoggle', (e) => {
  // Focus has gone back to its opener (surfaceClosed, the document's listener).
  if (e.newState !== 'closed') return;
  clearMessageMenu();
});
$('message-menu').addEventListener('click', (e) => {
  if (currentLayout() !== 'phone' || e.target !== e.currentTarget) return;
  const box = e.currentTarget.getBoundingClientRect();
  if (e.clientX < box.left || e.clientX >= box.right || e.clientY < box.top || e.clientY >= box.bottom) closeMessageMenu();
});
$('message-menu').addEventListener('toggle', () => {
  const menu = $('message-menu');
  if (menu.matches(':popover-open')) return;
  // Catch up on anything the open menu held back.
  renderFeed().catch(() => {});
});
// Esc belongs to the menu first: it closes the menu and nothing else.
$('message-menu').addEventListener('keydown', (e) => {
  const menu = $('message-menu');
  if (e.key === 'Escape') {
    e.preventDefault();
    e.stopPropagation();
    // Focus goes back to its opener (surfaceClosed).
    menu.hidePopover();
    return;
  }
  if (currentLayout() === 'phone' && e.key === 'Tab') {
    const buttons = tabbable(menu);
    const at = buttons.indexOf(document.activeElement);
    buttons[(at + (e.shiftKey ? -1 : 1) + buttons.length) % buttons.length]?.focus();
    e.preventDefault();
    return;
  }
  if (!['ArrowDown', 'ArrowUp'].includes(e.key) && !(e.target.closest('.message-shortcuts') && ['ArrowLeft', 'ArrowRight'].includes(e.key))) return;
  const items = [...menu.querySelectorAll('button')];
  const at = items.indexOf(document.activeElement);
  items[(at + (['ArrowDown', 'ArrowRight'].includes(e.key) ? 1 : -1) + items.length) % items.length]?.focus();
  e.preventDefault();
});

// Hover toolbar: two quick reactions, add reaction, reply, thread, more.
// Shown on hover and whenever focus is inside the message.
const HOVER_REACTIONS = ['👍', '🔥'];
// Every action resolves the message when used (`cid`: by id, as it is now),
// so a toolbar never acts on a body the message no longer has. `msg` decides
// only what the toolbar offers. In a thread's pane (`inThread`, work package
// 6): no Reply and no thread of its own (one level).
function hoverBar(cid, msg, { inThread = false, replies = 0 } = {}) {
  const kind = msg.kind;
  const now = (fn) => () => { const m = currentMessage(cid); if (m) fn(m); };
  const bar = element('div', '', 'hovbar');
  bar.setAttribute('role', 'toolbar');
  bar.setAttribute('aria-label', 'Message actions');
  const tool = (label, content, run, ctl) => {
    const b = element('button', '', 'hb');
    b.type = 'button';
    b.dataset.ctl = 'msg:' + cid + ':' + ctl;
    b.title = label;
    b.setAttribute('aria-label', label);
    if (typeof content === 'string') b.append(element('span', content, 'hb-glyph'));
    else b.append(content);
    b.onclick = (e) => run(e.currentTarget);
    return b;
  };
  // Reactions post: not where this member can't send (the host refuses).
  if (!sendBlocked(channelById(cidChannel(cid)))) {
    for (const glyph of HOVER_REACTIONS) bar.append(tool('React ' + glyph, glyph, () => reactNow(cid, glyph), 'react:' + glyph));
    const add = tool('Add reaction', svgUse('smile', 's'), (b) => openEmojiPicker(b, (picked) => reactNow(cid, picked), cid), 'add-reaction');
    add.setAttribute('aria-haspopup', 'dialog');
    add.setAttribute('aria-expanded', 'false');
    bar.append(add);
  }
  if (!kind && msg.author_id === settings?.me?.member_id && !sendBlocked(channelById(cidChannel(cid)))) {
    bar.append(tool('Edit message', svgUse('edit', 's'), now(m => {
      const row = feedRowFor(cid);
      if (row && m.author_id === settings?.me?.member_id && !sendBlocked(channelById(cidChannel(cid)))) editMessage(m, row);
    }), 'edit'));
  } else if (!kind && !inThread) bar.append(tool('Reply', svgUse('reply', 's'), now((m) => setReply(m)), 'reply'));
  if (inThread) {
    // Nothing more: the pane is the thread.
  } else if (canHaveThread(msg)) {
    // Work package 6: opens the thread pane (empty for a new thread).
    const thread = tool(replies ? 'Open thread' : 'Start thread', svgUse('thread', 's'), (b) => { const m = currentMessage(cid); if (m) openThread(m.seq, b); }, 'thread');
    thread.dataset.hook = 'thread';
    bar.append(thread);
  }
  const more = tool('More', svgUse('more', 's'), (b) => openMessageMenu(cid, b), 'more');
  more.setAttribute('aria-haspopup', 'menu');
  more.setAttribute('aria-expanded', 'false');
  more.setAttribute('aria-controls', 'message-menu');
  bar.append(more);
  // Arrow keys move along the toolbar.
  bar.addEventListener('keydown', (e) => {
    if (!['ArrowLeft', 'ArrowRight'].includes(e.key)) return;
    const tools = [...bar.querySelectorAll('button')].filter((b) => b.getClientRects().length);
    const at = tools.indexOf(document.activeElement);
    tools[(at + (e.key === 'ArrowRight' ? 1 : -1) + tools.length) % tools.length]?.focus();
    e.preventDefault();
  });
  return bar;
}
// Only the selected row owns the phone touch target. The rail is reserved
// on all messages so selecting a row never rewraps it or scrolls the feed.
function selectPhoneMessage(row) {
  const previous = $('feed').querySelector('[data-action-selected]');
  if (previous && previous !== row) previous.removeAttribute('data-action-selected');
  if (row?.dataset.cid) {
    row.setAttribute('data-action-selected', '');
    positionMessageAction(row);
  }
}
function positionMessageAction(row) {
  const button = row?.querySelector(':scope > .post-more');
  if (!button) return;
  const feed = $('feed').getBoundingClientRect();
  const bounds = row.getBoundingClientRect();
  const top = Math.max(feed.top, $('unread-bar').getBoundingClientRect().bottom);
  const bottom = $('jump-present').hidden ? feed.bottom : Math.min(feed.bottom, $('jump-present').getBoundingClientRect().top);
  const height = button.offsetHeight;
  const line = row.querySelector('.post-text, .post-head')?.getBoundingClientRect() ?? bounds;
  const middle = Math.min(line.top + height / 2, bounds.top + bounds.height / 2);
  const visible = bounds.bottom > top && bounds.top < bottom && bottom - top >= height;
  button.classList.toggle('outside-feed', !visible);
  if (!visible) {
    // Keep an offscreen control by its own message, so keyboard navigation
    // can bring the correct row back into view.
    button.style.removeProperty('top');
    button.style.removeProperty('--action-shift');
    return;
  }
  const y = Math.min(bottom - height, Math.max(top, middle - height / 2));
  // At the last line the hit area moves in, but the smaller face can
  // still centre on that line without falling outside the target.
  const spare = (height - cssPx('--ctl-h-xs', 24)) / 2;
  const shift = Math.min(spare, Math.max(-spare, middle - (y + height / 2)));
  button.style.top = (y - bounds.top) + 'px';
  button.style.setProperty('--action-shift', shift + 'px');
}
$('feed').addEventListener('focusin', (e) => {
  if (currentLayout() === 'phone') selectPhoneMessage(e.target.closest('#feed > .post'));
});
$('feed').addEventListener('click', (e) => {
  if (currentLayout() !== 'phone' || e.defaultPrevented || !getSelection()?.isCollapsed) return;
  if (e.target.closest('button, a, input, textarea, video, [role=button], .attachment, .rx')) return;
  selectPhoneMessage(e.target.closest('#feed > .post'));
});
window.addEventListener('noise:layout', ({ detail }) => {
  if (detail.layout !== 'phone' && detail.previous !== 'phone') return;
  closeMessageMenu();
  selectPhoneMessage(null);
  for (const who of $('feed').querySelectorAll('.post-who')) who.syncProfile?.();
});
// Touch has no hover: a ⋯ button on each message opens the same menu.
function touchActions(cid) {
  const b = element('button', '', 'post-more');
  b.type = 'button';
  b.dataset.ctl = 'msg:' + cid + ':actions';
  b.setAttribute('aria-label', 'Message actions');
  b.setAttribute('aria-haspopup', 'menu');
  b.setAttribute('aria-expanded', 'false');
  b.setAttribute('aria-controls', 'message-menu');
  b.append(svgUse('more', 's'));
  b.onclick = () => openMessageMenu(cid, b);
  return b;
}

function avatarFor(authorId, name) {
  const profile = profiles.get(authorId) || (authorId === settings?.me?.member_id ? settings.me : { member_id: authorId });
  return settings.badge('member', profile, name);
}
// Name and avatar open the profile card, by pointer or keyboard.
function inspectable(target, memberId, name) {
  if (!memberId || !profiles.has(memberId)) return;
  target.classList.add('is-clickable');
  target.tabIndex = 0;
  target.setAttribute('role', 'button');
  target.setAttribute('aria-haspopup', 'dialog');
  target.setAttribute('aria-expanded', 'false');
  if (!target.textContent.trim()) target.setAttribute('aria-label', name + ' profile');
  const inspect = (e) => openMemberCard(memberId, e.currentTarget, e);
  target.onclick = inspect;
  target.onkeydown = (e) => {
    if (e.key !== 'Enter' && e.key !== ' ') return;
    e.preventDefault();
    e.stopPropagation();
    inspect(e);
  };
  target.oncontextmenu = (e) => { e.preventDefault(); openMemberMenu(memberId, e.currentTarget, e); };
}

// What a queued message says, with a recovery action for each state
// (mockup states: outbox).
const FAILURE_REASON = {
  file_too_large: 'file too large for this server',
  insufficient_space: 'the server is out of space',
  invalid_input: 'the server refused the message',
  conflict: 'the server refused the message',
  not_found: 'the channel is gone',
};
// Refusals that are about the attached files, not the text.
const FILE_FAILURES = ['file_too_large', 'insufficient_space', 'content_type', 'inline_content_type', 'filename', 'dimensions', 'empty_inline_image', 'sha256_mismatch', 'exceeds_declared_size', 'too_many_staged_uploads', 'upload'];
const fileFailure = (item) => item.files?.length > 0 && !!item.body?.trim() && FILE_FAILURES.some((code) => String(item.reason || '').includes(code));
// Feed and Unsent use the same eligibility rules, order and confirmation.
const recovering = new Set(), recoveryErrors = new Map(), expandedFiles = new Set();
function canRecover(item) {
  const destination = channelById(item.c);
  return item.state !== 'failed_access' && item.state !== 'pending' &&
    !/^(not_found|conflict:thread_root_gone|conflict:dm_redirected|forbidden)(:|$)/.test(item.reason || '') &&
    !!destination && !sendBlocked(destination);
}
function updateRecovery(id) {
  for (const row of document.querySelectorAll('[data-outbox-id="' + CSS.escape(id) + '"]')) {
    const busy = recovering.has(id);
    for (const b of row.querySelectorAll('[data-recover]')) {
      b.disabled = busy || (b.dataset.recover !== 'discard' && !navigator.onLine);
    }
    const note = row.querySelector('.recovery-status');
    if (note) note.textContent = busy ? 'Working…' : recoveryErrors.get(id) || '';
  }
}
async function recoverMessage(item, current, action) {
  if (store !== current || sessionLocked || current.lockedNow || recovering.has(item.id)) return;
  if (action !== 'discard' && (!navigator.onLine || !canRecover(item))) return;
  if ($('unsent-dialog').open) {
    // Disabling a focused Retry/Send drops focus to the document. Put it
    // on the item so a later outbox refresh can find its next neighbour.
    $('unsent-list').querySelector('[data-outbox-id="' + CSS.escape(item.id) + '"]')?.focus({ preventScroll: true });
  }
  recovering.add(item.id);
  recoveryErrors.delete(item.id);
  updateRecovery(item.id);
  try {
    if (action === 'discard') await current.discard(item.id, item);
    else if (action === 'text') {
      const replacement = await current.retryWithoutFiles(item.id, item);
      if (replacement && current === store) await current.flush(replacement);
    } else await current.flush(item.id, item);
  } catch (error) {
    if (store !== current || sessionLocked) return;
    if (error.message !== 'message changed') handleError(error, current);
    recoveryErrors.set(item.id, error.message === 'message changed'
      ? 'This message changed. Review it again.' : 'Couldn’t complete this action. Try again.');
  } finally {
    recovering.delete(item.id);
    if (store === current && !sessionLocked) {
      updateRecovery(item.id);
      syncUnsent();
      renderFeed().catch(() => {});
      if (action !== 'discard') refresh();
    }
  }
}
function outboxActions(item, current, review = false) {
  const actions = element('div', '', 'unsent-acts');
  const act = (label, action) => {
    const b = element('button', label, 'sst-act btn');
    b.type = 'button';
    if (action === 'copy') b.onclick = () => copyText(item.body, b);
    else {
      b.dataset.recover = action;
      b.disabled = recovering.has(item.id) || (action !== 'discard' && !navigator.onLine);
      if (action === 'discard' || action === 'text') {
        b.setAttribute('aria-haspopup', 'dialog');
        b.onclick = () => confirmRecovery(item, current, action, b);
      } else b.onclick = () => recoverMessage(item, current, action);
    }
    actions.append(b);
  };
  if (canRecover(item)) {
    if (item.state === 'review') act('Send', 'send');
    else if (!String(item.reason || '').startsWith('file_too_large')) act('Retry', 'retry');
    if (item.state === 'failed' && fileFailure(item)) act('Send text only', 'text');
  }
  if (item.body && (review || !canRecover(item)) && item.state !== 'pending') act('Copy text', 'copy');
  if (item.state !== 'pending' || !navigator.onLine) act('Discard', 'discard');
  const note = element('span', recovering.has(item.id) ? 'Working…' : recoveryErrors.get(item.id) || '', 'recovery-status');
  note.setAttribute('role', 'status');
  actions.append(note);
  return actions;
}
// Why a queued message failed, in words.
function failureText(item) {
  if (item.reason === 'conflict:thread_root_gone:expired') return 'the thread’s first message expired';
  if (item.reason === 'conflict:thread_root_gone') return 'the thread’s first message was deleted';
  if (item.reason === 'conflict:dm_redirected') return 'new messages now go to your home conversation';
  return FAILURE_REASON[String(item.reason || '').split(':')[0]] || 'the server didn’t accept it';
}
function outboxStatus(item, current) {
  const line = element('div', '', 'sst');
  let why, symbol;
  if (item.state === 'review') {
    line.classList.add('is-warn');
    symbol = 'alert';
    why = 'Not sent after you signed in again';
  } else if (item.state === 'failed') {
    line.classList.add('is-err');
    symbol = 'x';
    why = 'Delivery failed: ' + failureText(item);
  } else if (item.state === 'failed_access') {
    line.classList.add('is-err');
    symbol = 'lock';
    const where = channel?.isDm ? 'this conversation' : '#' + (channel?.name || 'this channel');
    why = 'You lost access to ' + where + ' · moved to Unsent in the server menu at the top of your channel list';
  } else {
    symbol = 'pulse';
    why = navigator.onLine ? 'Sending…' : 'Offline · sends when you’re back';
  }
  line.append(svgUse(symbol, 'xs'), element('span', why, 'post-state'));
  if (item.state !== 'pending' || !navigator.onLine) line.append(outboxActions(item, current));
  return line;
}

// The reply quote: who and a short excerpt. Spoilers stay concealed.
function replyPreview(target) {
  if (!target) return 'Original message unavailable';
  const gist = gistOf(target);
  if (gist.kind !== 'text') return gist.text || '…';
  return excerpt(parseMarkdown(target.body || ''), 60) || '…';
}

/**
 * One message line. The first line of a group carries the avatar, name, role
 * and time; later lines show their time in the gutter on hover or focus.
 * `item` is a queued outbox entry (not yet on the host). Work package 6:
 * `thread` ({ summary, unread }) draws a root's thread row; `inThread` draws
 * a line of the thread pane, `isNew` with "new" after the name (the first
 * reply from someone else after the thread's read marker).
 */
function messageRow(msg, { cont = false, item = null, bySeq = new Map(), gifs = null, channel: from = null, thread = null, inThread = false, isNew = false, bare = false } = {}) {
  const me = settings?.me?.member_id;
  const authorId = item ? me : msg.author_id;
  const name = authorId === me ? (myName() || 'You') : (members.get(authorId) || 'Former member');
  const row = element('article', '', 'post ' + (cont ? 'is-cont' : 'is-first'));
  if (!bare) row.tabIndex = -1;
  if (msg.seq != null) row.dataset.seq = String(msg.seq);
  row.dataset.at = String(msg.created_at_ms);
  if (authorId === me) row.dataset.own = '';
  if (item) {
    row.classList.add('is-pending', 'is-' + item.state);
    row.dataset.outboxId = item.id;
  }
  if (inThread) row.classList.add('in-thread');
  row.setAttribute('aria-label', name + ', ' + clock.format(msg.created_at_ms) + (isNew ? ', new' : ''));

  if (msg.reply_to_seq != null) {
    row.classList.add('has-rp');
    const target = bySeq.get(msg.reply_to_seq);
    const rp = element('div', '', 'rp');
    const who = target ? (members.get(target.author_id) || (target.author_id === me ? myName() : 'Former member')) : '';
    const preview = replyPreview(target);
    if (target) rp.append(avatarFor(target.author_id, who), element('b', who));
    rp.append(element('span', preview, 'rp-text'));
    if (!bare) {
      rp.tabIndex = 0;
      rp.setAttribute('role', 'button');
      rp.setAttribute('aria-label', target ? 'Replying to ' + who + ': ' + preview + '. Jump to the original.' : 'Original message unavailable');
      rp.onclick = () => jumpToMessage(msg.reply_to_seq);
      rp.onkeydown = (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); jumpToMessage(msg.reply_to_seq); } };
    }
    row.append(rp);
  }

  if (cont) row.append(timeEl(msg.created_at_ms, 'gut'));
  else {
    const avatar = avatarFor(authorId, name);
    if (!bare) inspectable(avatar, authorId, name);
    avatar.dataset.ctl = 'avatar';
    row.append(avatar);
  }
  const main = element('div', '', 'post-main');
  if (!cont) {
    const head = element('div', '', 'post-head');
    const who = element('strong', name, 'post-who');
    if (!bare) {
      who.syncProfile = () => {
        if (inThread || currentLayout() !== 'phone') { inspectable(who, authorId, name); return; }
        who.classList.remove('is-clickable');
        for (const attr of ['role', 'tabindex', 'aria-haspopup', 'aria-expanded']) who.removeAttribute(attr);
        who.onclick = who.onkeydown = who.oncontextmenu = null;
      };
      who.syncProfile();
    }
    who.dataset.ctl = 'author';
    head.append(who);
    const role = roleLabelFor(authorId);
    if (role && role !== 'Owner') head.append(element('span', role === 'Moderator' ? 'Mod' : role, 'role'));
    // The thread pane (mockup thrp): "Theo ● new same on the laptop".
    if (isNew) {
      const mark = element('span', '', 'thr-new');
      mark.append(element('span', '', 'thr-new-dot'), document.createTextNode('new'));
      mark.querySelector('.thr-new-dot').setAttribute('aria-hidden', 'true');
      head.append(mark);
    }
    head.append(timeEl(msg.created_at_ms, 'post-time'));
    main.append(head);
  }

  const body = msg.body || '';
  if (bare) {
    // A snapshot has no link, preview, spoiler, attachment or reaction actions.
    const labels = [visibleText(parseMarkdown(body)), ...(msg.attachments || []).map(file => file.filename),
      ...(msg.reactions || []).map(r => r.emoji + ' ' + r.count)];
    if (msg.edited_at_ms) labels.push('(edited)');
    main.append(element('div', labels.filter(Boolean).join('\n'), 'post-text'));
    row.append(main);
    return row;
  }
  // The message's id for the content signal (history rows only: cached,
  // or from a search's window of older messages, `channel`, or a reply in
  // the open thread's pane).
  const cid = (gifs || from != null) ? contentId(gifs?.channel ?? from, msg)
    : inThread && !item && threadView.channel != null ? contentId(threadView.channel, msg) : null;
  // Row actions find the message again by this id when used (currentMessage).
  if (cid) row.dataset.cid = cid;
  const rich = renderRichBody(body, {
    previewsEnabled: externalPreviews,
    emojiCache,
    myName: myName(),
    names: memberNames(),
    onFavoriteGif: (u) => saveFavoriteGif(u),
    onPreviewImage: (opts) => openImageLightbox({ ...opts, from: cid && { id: cid, shows: (m) => visibleLinks(parseMarkdown(m.body || '')).includes(opts.src) }, outbox: item?.id ?? null }),
    onCopy: copyText,
    icon: svgUse,
    revealed: spoilerMemory(cid, body),
  });
  if (rich.hasMention && authorId !== me) row.classList.add('is-mention');
  if (gifs) noteGifs(gifs, rowKey(msg), msg.seq, body, rich.links);
  main.append(rich.fragment);
  if (msg.edited_at_ms) {
    const edited = element('span', '(edited)', 'edited');
    edited.title = 'Edited ' + joinedDate.format(msg.edited_at_ms) + ' ' + clock.format(msg.edited_at_ms);
    const last = main.lastElementChild;
    if (last?.classList.contains('post-text')) last.append(' ', edited);
    else main.append(edited);
  }
  const files = msg.attachments || item?.files || [];
  const fileFrom = (file) => cid && { id: cid, shows: (m) => (m.attachments || []).some((f) => f.attachment_id === file.attachment_id && f.sha256 === file.sha256 && (!!f.blob || !!historyFiles.held(fileKey(f)))) };
  // A history file without its bytes is fetched once it is on screen (the
  // store downloads each file once, whoever asks).
  const fileChannel = gifs?.channel ?? from ?? (inThread ? threadView.channel : channel?.channel_id);
  const current = store;
  const fetchFile = (file) => item || file.blob || current == null || fileChannel == null || msg.seq == null ? null
    : () => current === store ? current.fetchFile(fileChannel, msg.seq, file) : Promise.reject(new Error('signed_out'));
  for (const file of files) main.append(historyFiles.row(file, { pending: !!item, onPreview: (opts) => openImageLightbox({ ...opts, from: fileFrom(file), outbox: item?.id ?? null }), key: fileKey(file, item), fetch: fetchFile(file) }));

  if (Array.isArray(msg.reactions) && msg.reactions.length) {
    const rx = element('div', '', 'post-reactions rx');
    // Most-used first; ties keep the host's order.
    for (const r of [...msg.reactions].sort((a, b) => (b.count || 0) - (a.count || 0))) {
      const mine = Array.isArray(r.member_ids) && r.member_ids.includes(me);
      const chip = element('button', '', 'reaction-chip' + (mine ? ' is-mine' : ''));
      chip.type = 'button';
      chip.setAttribute('aria-pressed', String(mine));
      chip.setAttribute('aria-label', r.emoji + ' ' + r.count + (mine ? ', you reacted' : ''));
      chip.append(element('span', r.emoji, 'reaction-glyph'), element('b', String(r.count), 'reaction-count'));
      chip.onclick = () => reactNow(cid, r.emoji);
      rx.append(chip);
    }
    main.append(rx);
  }
  if (thread) main.append(threadRow(msg, thread));
  if (item) main.append(outboxStatus(item, store));
  row.append(main);
  if (!item && msg.message_id != null && store && cid) row.append(hoverBar(cid, msg, { inThread, replies: thread?.summary?.count || 0 }), touchActions(cid));
  // Its controls' keys name the message (`msg:<cid>:…`), so an opener is
  // found again in whatever row draws it next.
  const scope = 'msg:' + (cid ?? 'o:' + (item?.id ?? '')) + ':';
  for (const el of row.querySelectorAll('[data-ctl]')) if (!el.dataset.ctl.startsWith('msg:')) el.dataset.ctl = scope + el.dataset.ctl;
  return row;
}
// One object URL per history file (or queued file) for as long as it shows.
const fileKey = (file, item = null) => item ? 'o:' + item.id + ':' + file.id : 'f:' + file.attachment_id + ':' + file.sha256;

// Go-live rows (mockup `ev`): quiet system lines (rc.8: no box), with the
// time and a Watch button that opens the stream without joining voice, like
// the sidebar's LIVE tag. The row names one publication (track and
// generation); Watch opens exactly that. Its dot (or icon) leads the text, so
// a wrapped line hangs under the words; the time and Watch trail, and go to
// a line of their own when the chat is too narrow for both.
// Joins and leaves in a voice room's chat are not shown (owner feedback
// rc.8): the host no longer writes them, and an older host's stay hidden.
// Go-live and "was live" rows are hidden too unless Settings › Appearance ›
// Stream activity in chat is on (rc.11, this device). Messages always show;
// a hidden row is read with the rest and never carries the NEW divider.
const PREVIEWS_KEY = 'noise.chat.external-previews.v1';
let externalPreviews = true;
try { externalPreviews = localStorage.getItem(PREVIEWS_KEY) !== 'off'; } catch {}
{
  const box = $('chat-external-previews');
  const apply = (enabled) => {
    if (box) box.checked = enabled;
    if (enabled === externalPreviews) return;
    externalPreviews = enabled;
    gifsChanged();
    if (store && channelSupportsChat(channel)) renderFeed({ reuse: true }).catch(() => {});
  };
  if (box) {
    box.checked = externalPreviews;
    box.addEventListener('change', () => {
      try { localStorage.setItem(PREVIEWS_KEY, box.checked ? 'on' : 'off'); } catch {}
      apply(box.checked);
      settings?.note('External previews: ' + (box.checked ? 'On' : 'Off'));
    });
  }
  window.addEventListener('storage', (e) => {
    if (e.key === PREVIEWS_KEY || e.key === null) apply(e.newValue !== 'off');
  });
}
const LIVE_ROWS_KEY = 'noise.chat.stream-activity.v1';
let liveRowsShown = false;
try { liveRowsShown = localStorage.getItem(LIVE_ROWS_KEY) === 'on'; } catch {}
const streamRow = (m) => m.kind === 'live' || m.kind === 'stream_end';
const quietRow = (m) => m.kind === 'voice_join' || m.kind === 'voice_leave' || (!liveRowsShown && streamRow(m));
{
  const box = $('chat-live-rows');
  const apply = (on) => {
    if (on === liveRowsShown) return;
    liveRowsShown = on;
    if (box) box.checked = on;
    if (store && channelSupportsChat(channel)) renderFeed({ reuse: true }).catch(() => {});
  };
  if (box) {
    box.checked = liveRowsShown;
    box.addEventListener('change', () => {
      try { localStorage.setItem(LIVE_ROWS_KEY, box.checked ? 'on' : 'off'); } catch {}
      apply(box.checked);
      settings?.note('Stream activity in chat: ' + (box.checked ? 'On' : 'Off'));
    });
  }
  // Another tab of this server changed it.
  window.addEventListener('storage', (e) => { if (e.key === LIVE_ROWS_KEY || e.key === null) apply(e.newValue === 'on'); });
}
function eventIdentity(ev) {
  return ev?.generation != null && ev?.track != null ? { track: Number(ev.track), generation: Number(ev.generation) } : null;
}
function eventRow(msg, readOnly = false) {
  const ev = msg.event || {};
  if (msg.kind === 'pin') return pinEventRow(msg, ev, readOnly);
  if (msg.kind === 'voice_invite') return voiceInviteRow(msg, ev, readOnly);
  const row = element('div', '', 'ev');
  row.ev = ev;
  row.dataset.seq = String(msg.seq);
  row.dataset.at = String(msg.created_at_ms);
  if ((Number.isSafeInteger(ev.member_id) ? ev.member_id : msg.author_id) === settings?.me?.member_id) row.dataset.own = '';
  row.dataset.kind = msg.kind || '';
  // A room activity row is written by the host as the system; its subject
  // is event.member_id (Host contract v3). The host's own go-live rows are
  // the member's.
  const subject = Number.isSafeInteger(ev.member_id) ? ev.member_id : msg.author_id;
  const who = members.get(subject) || (subject === settings?.me?.member_id ? myName() : 'Former member');
  const text = element('span', '', 'ev-text');
  if (msg.kind === 'live' && ev.room_id != null) {
    row.dataset.room = String(ev.room_id);
    row.dataset.member = String(subject);
    // Phones say "Mara is live" (or "was live" once it ended, set by
    // syncEventRows); wider layouts name the room.
    // In the room's own chat the room goes without saying (mockup drawer).
    // In the room's own chat the room goes without saying, and the row is
    // as drawn: no stream spec, and Watch only while it is not on screen.
    if (channel?.kind === 'voice' && channel.channel_id === Number(ev.room_id)) {
      row.dataset.inRoom = '';
      text.append(element('b', who), ' went live' + (ev.title ? ' · ' + streamTitle(ev.title, who) : ''));
    }
    else text.append(element('b', who), element('span', ' went live in ', 'ev-long'), element('b', roomName(ev.room_id, ev.room_name), 'ev-long'), element('span', ' was live', 'ev-short'));
  } else if (channel?.kind === 'voice' && msg.kind === 'stream_end') {
    const duration = Number.isSafeInteger(ev.duration_ms) && ev.duration_ms >= 0 ? spanText(ev.duration_ms) : '';
    // The duration never truncates: a narrow drawer wraps the row before it
    // and keeps "1 h 12 min" whole (mockup drawer).
    text.append(element('b', who), ' was live');
    if (duration) text.append(' · ', element('span', duration, 'ev-dur'));
    row.classList.add('past');
  } else if (msg.kind === 'join') {
    // A member's first arrival (work package 11; the host posts it to the
    // first public text channel). Names come from the roster, so renames
    // follow and a removed inviter is left out.
    const inviter = Number.isSafeInteger(ev.invited_by) ? members.get(ev.invited_by) : null;
    text.append(element('b', who), document.createTextNode(' joined ' + serverName() + (inviter ? ' · invited by ' + inviter : '')));
  } else {
    text.append(element('b', who), document.createTextNode(' ' + (msg.body || '')));
  }
  const spec = element('span', streamSpec(ev), 'mono ev-spec');
  spec.hidden = !spec.textContent;
  const time = timeEl(msg.created_at_ms, 'mono ev-time');
  if (msg.kind === 'stream_end') time.prepend('ended ');
  // First arrivals are green, ended streams grey, go-live red (mockup ev).
  text.prepend(element('span', '', 'dotlive' + (msg.kind === 'join' ? ' g' : '')));
  const meta = element('span', '', 'ev-meta');
  meta.append(spec, time);
  row.append(text, meta);
  // A snapshot (the message context dialog, work package 6) has no Watch.
  if (readOnly) return row;
  const watch = element('button', '', 'btn ev-watch');
  watch.type = 'button';
  watch.append(svgUse('eye', 's'), element('span', 'Watch'));
  watch.setAttribute('aria-label', 'Watch ' + who + '’s stream');
  watch.hidden = true;
  watch.onclick = () => { void watchStream(Number(row.dataset.room), Number(row.dataset.member), row.liveIdent ?? eventIdentity(ev), watch); };
  meta.append(watch);
  return row;
}
// The host writes one system row in the pair's DM. Rendering history never
// delivers an alert. Only a pending invitation can offer Join.
function voiceInviteRow(msg, ev, readOnly) {
  const row = element('div', '', 'ev ev-voice-invite');
  row.ev = ev;
  row.dataset.seq = String(msg.seq);
  row.dataset.at = String(msg.created_at_ms);
  row.dataset.kind = msg.kind;
  row.dataset.inviteId = String(ev.invite_id);
  const own = msg.author_id === settings?.me?.member_id;
  if (own) row.dataset.own = '';
  const text = element('span', '', 'ev-text');
  text.append(svgUse('vol', 's ev-icon'), element('b', own ? 'You' : members.get(msg.author_id) || 'Former member'),
    own ? ' sent an invite to ' : ' invited you to ', element('b', '', 'ev-invite-room'));
  const meta = element('span', '', 'ev-meta');
  meta.append(timeEl(msg.created_at_ms, 'mono ev-time'), element('small', '', 'ev-invite-state'));
  if (!own && !readOnly) {
    const join = element('button', 'Join', 'btn ev-join');
    join.type = 'button';
    join.dataset.action = 'vi-join';
    join.onclick = () => mgmt?.joinInvitation(ev.invite_id);
    meta.append(join);
  }
  row.append(text, meta);
  syncInviteRow(row);
  return row;
}
function syncInviteRow(row) {
  const ev = row.ev;
  const room = settings?.channels?.find((c) => c.channel_id === ev.room_id && c.kind === 'voice' && c.accessible);
  row.querySelector('.ev-invite-room').textContent = room?.name || 'a voice channel';
  const state = mgmt?.inviteState(ev, 'own' in row.dataset) ?? 'Unavailable';
  const label = row.querySelector('.ev-invite-state');
  label.hidden = !state;
  label.textContent = state;
  const join = row.querySelector('.ev-join');
  if (join) join.hidden = !!state;
}
let inviteRowTimer = 0;
function syncInviteRows() {
  clearTimeout(inviteRowTimer);
  let next = Infinity;
  const now = Date.now();
  for (const row of $('feed').querySelectorAll('.ev-voice-invite')) {
    syncInviteRow(row);
    if (row.ev.expires_at_ms > now) next = Math.min(next, row.ev.expires_at_ms);
  }
  if (Number.isFinite(next)) inviteRowTimer = setTimeout(syncInviteRows, next - now + 1);
}
// First arrivals in a row are one row (rc.3): "Mara, Jules and 6
// others joined After Hours", at the time of the latest; the tooltip names
// them all.
function joinRunRow(run, readOnly = false) {
  const row = eventRow(run.at(-1), readOnly);
  const names = [...new Set(run.map((m) => {
    const id = Number.isSafeInteger(m.event?.member_id) ? m.event.member_id : m.author_id;
    return members.get(id) || (id === settings?.me?.member_id ? myName() : 'Former member');
  }))];
  const text = row.querySelector('.ev-text');
  const dot = text.querySelector('.dotlive');
  const shown = names.length > 3 ? names.slice(0, 2) : names.slice(0, -1);
  const rest = names.length > 3 ? (names.length - 2) + ' others' : null;
  const parts = [];
  shown.forEach((n, i) => { if (i) parts.push(', '); parts.push(element('b', n)); });
  if (names.length > 1) parts.push(' and ', rest ? document.createTextNode(rest) : element('b', names.at(-1)));
  else parts.push(element('b', names[0]));
  text.replaceChildren(dot, ...parts, document.createTextNode(' joined ' + serverName()));
  row.title = names.join(', ');
  row.dataset.joins = String(run.length);
  return row;
}
// "Jamie pinned a message" (work package 6): the go-live row's compact form,
// a pin instead of the live dot, and Jump to the message it names.
function pinEventRow(msg, ev, readOnly) {
  const row = element('div', '', 'ev ev-pin');
  row.dataset.seq = String(msg.seq);
  row.dataset.at = String(msg.created_at_ms);
  if (msg.author_id === settings?.me?.member_id) row.dataset.own = '';
  row.dataset.kind = 'pin';
  const who = members.get(msg.author_id) || (msg.author_id === settings?.me?.member_id ? myName() : 'Former member');
  const text = element('span', '', 'ev-text');
  text.append(svgUse('pin', 's ev-icon'), element('b', who), document.createTextNode(' pinned a message'));
  const meta = element('span', '', 'ev-meta');
  meta.append(timeEl(msg.created_at_ms, 'mono ev-time'));
  row.append(text, meta);
  if (readOnly) return row;
  const jump = element('button', '', 'btn ev-jump');
  jump.type = 'button';
  jump.append(element('span', 'Jump'));
  jump.setAttribute('aria-label', 'Jump to the message ' + who + ' pinned');
  jump.hidden = !Number.isSafeInteger(ev.seq);
  jump.onclick = () => jumpToMessage(ev.seq);
  meta.append(jump);
  return row;
}
// The publication a go-live row names, while it is still live. Rows from
// before publications were named match the member's stream in the room.
function liveTrack(roomId, memberId, ident = null) {
  return media?.rooms?.get(roomId)?.tracks?.find((t) => t.kind === 'video' && t.rendition_of == null && t.member_id === memberId &&
    (!ident || (t.track === ident.track && t.generation === ident.generation))) || null;
}
function watchAction(roomId, memberId) {
  return document.querySelector('#voice-room-' + roomId + ' .media-source[data-member-id="' + memberId + '"] [data-action="watch-stream"]');
}
// Watch one publication. True only once it is actually being watched; every
// other outcome says why in the status line.
// Resolves true once the stream is actually being watched (its connection is
// up), false when it ended, was refused or failed to connect.
async function watchStream(roomId, memberId, ident = null, from = null) {
  const track = liveTrack(roomId, memberId, ident);
  if (!track || !media) {
    status('That stream has ended.');
    syncEventRows();
    return false;
  }
  const key = [roomId, track.track, track.generation, track.member_id].join('/');
  if (!media.watching?.has(key)) {
    const action = watchAction(roomId, memberId);
    if (action?.disabled && action.getAttribute('aria-pressed') !== 'true') {
      status(action.title || 'This browser can’t play that stream.');
      return false;
    }
    if (media.watching?.size >= 2) {
      media.chooseReplacement(roomId, track, from);
      return false;
    }
  }
  const started = media.startWatching(roomId, track);
  syncLiveTags();
  const ok = await started;
  syncLiveTags();
  if (!ok && !media.watching.get(key)?.decodeOverlay) status('That stream couldn’t be opened.');
  return ok;
}
// A row is live while its publication is; only the newest row per member and
// room can be. Others read as past (dashed, no Watch).
function syncEventRows() {
  syncInviteRows();
  const seen = new Set();
  for (const row of [...$('feed').querySelectorAll('.ev[data-room]')].reverse()) {
    const key = row.dataset.room + ':' + row.dataset.member;
    // The newest row of a member in a room stands for their stream there
    // now, also one restarted since (a new generation). Offline, no
    // stream is known to be live: no Watch until presence is back.
    const room = Number(row.dataset.room), member = Number(row.dataset.member);
    const track = seen.has(key) || !navigator.onLine ? null : liveTrack(room, member, eventIdentity(row.ev)) || liveTrack(room, member);
    seen.add(key);
    row.liveIdent = track ? { track: track.track, generation: track.generation } : null;
    row.classList.toggle('past', !track);
    const short = row.querySelector('.ev-short');
    if (short) short.textContent = track ? ' is live' : ' was live';
    const watch = row.querySelector('.ev-watch');
    const inRoom = 'inRoom' in row.dataset;
    watch.hidden = !track || (inRoom && !!media?.watching?.has([row.dataset.room, track.track, track.generation, track.member_id].join('/')));
    // The host records what the stream started with; fill gaps from the live track.
    const spec = row.querySelector('.ev-spec');
    if (inRoom) spec.hidden = true;
    else if (track) {
      const ev = row.ev || {};
      spec.textContent = streamSpec({ codec: ev.codec || track.codec, height: ev.height || track.format?.height, fps: ev.fps || track.format?.fps });
      spec.hidden = !spec.textContent;
    }
  }
}

// Who was active in a quiet voice room lately (its empty card, rc.8), from
// the room's chat as this page last read it: the latest three others who
// posted or went live there (or joined, in an older host's rows), and when.
function recentInRoom(id) {
  const read = lastFeedRead;
  if (!read || read.store !== store || read.channel !== id || read.history?.locked) return '';
  const me = settings?.me?.member_id, rows = read.history?.messages || [], names = [];
  let at = 0;
  for (let i = rows.length - 1; i >= Math.max(0, rows.length - 200) && names.length < 3; i--) {
    const m = rows[i];
    const who = m.kind && m.kind !== 'pin' && Number.isSafeInteger(m.event?.member_id) ? m.event.member_id : m.author_id;
    const name = Number.isSafeInteger(who) && who !== me ? members.get(who) : null;
    if (!name || names.includes(name)) continue;
    names.push(name);
    at ||= m.created_at_ms;
  }
  return names.length ? 'Recently here: ' + names.join(', ') + ' · ' + ago(at) : '';
}
function paintQuietRecent() {
  const line = document.querySelector('#room-media .quiet-room .quiet-recent');
  if (!line) return;
  const text = channel?.kind === 'voice' ? recentInRoom(channel.channel_id) : '';
  line.textContent = text;
  line.hidden = !text;
}

const dayText = (ms) => dayStamp(ms) === dayStamp(Date.now()) ? 'Today' : dayLabel.format(ms);
function dayDivider(ms) {
  const div = element('div', '', 'date-divider day');
  div.setAttribute('role', 'separator');
  div.append(element('span', dayText(ms)));
  return div;
}
function newDivider() {
  const div = element('div', '', 'newline');
  div.setAttribute('role', 'separator');
  div.setAttribute('aria-label', 'New messages');
  div.append(element('span', 'NEW'));
  return div;
}
// Before a channel's first sync: a quiet loading state.
function loadingFeed() {
  const box = element('div', '', 'feed-empty emp feed-loading');
  box.setAttribute('aria-busy', 'true');
  const lines = element('div', '', 'feed-skeleton');
  lines.setAttribute('aria-hidden', 'true');
  for (let i = 0; i < 3; i++) lines.append(element('div', '', 'sk-row'));
  box.append(lines, element('p', navigator.onLine ? 'Loading messages…' : 'Messages load when you’re back online.'));
  return box;
}
// Designed empty state with one clear action (mockup states: empty). Locked
// history says what to do: sign in again through the usual flow, or check
// access again once online.
function emptyFeed(locked, sessionLocked = false, offline = false) {
  const box = element('div', '', 'feed-empty emp');
  const ill = element('div', '', 'ill');
  const action = (label, run, primary = false) => {
    const go = element('button', '', 'btn btn-accent');
    go.type = 'button';
    if (primary) go.dataset.primaryAction = '';
    go.append(element('span', label));
    go.onclick = run;
    return go;
  };
  if (locked) {
    ill.append(svgUse('lock', 'l'));
    box.append(ill, element('h3', 'History is locked on this device'));
    if (sessionLocked) {
      box.append(element('p', 'Your session ended. Sign in again to read this channel’s messages here; nothing saved on this device is lost.'),
        action('Sign in again', signInAgain, true));
    } else if (offline) {
      // Reopened without the host (rc.3 FUNC-01): a private channel's
      // history waits until the host has confirmed this session.
      box.append(element('p', 'Private channels open once the server confirms your session. Reconnect to read this channel’s messages here.'),
        action('Retry', () => tryOnline(true)));
    } else if (navigator.onLine) {
      box.append(element('p', 'This device’s access to the private channel has lapsed. Check again to reload its messages.'),
        action('Check access', () => refresh()));
    } else {
      box.append(element('p', 'This device’s access to the private channel has lapsed. Reconnect to read its messages here.'));
    }
    return box;
  }
  const dm = !!channel?.isDm;
  if (dm) {
    ill.append(svgUse('at', 'l'));
    box.append(ill, element('h3', 'This is the start of your conversation with ' + channel.name),
      element('p', 'Messages here are only between the two of you.'), action('Say hi', () => $('message').focus()));
  } else {
    box.classList.add('empty-greeting');
    box.append(element('h3', 'Welcome to ' + (channel?.kind === 'voice' ? channel.name : '#' + channel?.name)));
  }
  return box;
}

// The feed keeps to the bottom while the reader is there, including when
// images, fonts or a narrower window change its height after a render.
let feedPinned = true;
// See keepHeld below.
let feedHold = null;
// Where stickFeed last put the feed, until the scroll event that caused.
// The feed can grow before that event runs (images loading after a render):
// the event then finds the feed short of its end, but nobody moved it, so
// it stays at the end. A feed with no box (a voice room's chat pane
// closed) has no offset to keep: it is stuck to its end ('end'), wherever
// the browser puts it once the pane shows again (an offset kept from
// before, clamped to what is drawn at that moment).
let feedStuck = null;
let observedFeedWidth = 0;
function stickFeed() {
  const feed = $('feed');
  // The window drawn away from the present: its tail is drawn, then stuck
  // to (renderFeed sticks a pinned feed).
  if (!feedWin.atTail()) { feedWin.toTail(); feedPinned = true; feedHold = null; renderFeed({ reuse: true }).catch(() => {}); }
  feed.scrollTop = feed.scrollHeight;
  feedPinned = true;
  feedHold = null;
  feedStuck = feed.getClientRects().length ? feed.scrollTop : 'end';
}
// A row held in place: a search result shown (showInFeed), or a place put
// back that is not the end (search's Esc). It keeps its place while the
// rows around it finish loading (images, which change their height),
// through every feed render (a NEW divider drawn once the read state
// arrives, an edit, arrivals) and when the feed itself gets shorter (search's
// bar mounts above it once the result is shown, a window resized), until
// the reader moves: input on the feed (a wheel, a pointer or touch going
// down, a key that scrolls), or a jump they ask for; never a scroll as such.
// The row is the message's, whatever key it is drawn under now (a window
// row the cache brings back, `w:m:` to `m:`). A row that fits stays wholly
// in view: the place it was put at, moved up as far as the feed's end now
// needs; a search result (`fit`) is moved down into view as well whenever it
// fits now (the feed grew since it was put there taller than the feed). One
// that does not fit shows its top. Meanwhile the feed is not at its end,
// whatever the height of what has loaded so far says.
function heldRow() {
  const h = feedHold;
  if (!h || channel?.channel_id !== h.channel) return null;
  const rows = [...$('feed').children];
  return (h.message != null && rows.find((n) => n.feedMessage === h.message)) || rows.find((n) => n.dataset.key === h.key) || null;
}
function keepHeld() {
  const feed = $('feed'), h = feedHold, kept = heldRow();
  if (!kept) { feedHold = null; return false; }
  feedStuck = null;
  h.key = kept.dataset.key;
  const box = kept.getBoundingClientRect(), top = feed.getBoundingClientRect().top;
  const end = feedEnd(feed);
  const room = end - box.height;
  // A result taller than the feed: its matching words placed again, on the
  // row and feed as they are now (a bar mounted, a window resized, the
  // layout switched, the row grown).
  if (h.fit && room < 0) h.offset = tallOffset(kept, h.terms, box, end) ?? h.offset;
  const want = !h.fit ? Math.max(Math.min(h.offset, room), Math.min(h.offset, 0))
    : room >= 0 ? Math.min(Math.max(h.offset, 0), room) : Math.max(Math.min(h.offset, 0), room);
  feed.scrollTop += box.top - top - want;
  feedPinned = false;
  // A search result's match in a wide code block: in view sideways too,
  // also once the row is drawn again (an edit: a new block, at its start)
  // and after a resize.
  if (h.fit) codeSideways(kept, h.terms);
  return true;
}
// Only the reader's input on the feed (a code block in it too) lets the
// hold go: a wheel, a pointer or a touch going down, a key that scrolls.
// Never a scroll as such: resizes, the browser's own clamping and anchoring
// and the hold's own placing all scroll, and the hold places again after
// them.
const SCROLL_KEYS = new Set(['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'PageUp', 'PageDown', 'Home', 'End', ' ']);
for (const type of ['wheel', 'touchstart', 'pointerdown', 'keydown']) {
  $('feed').addEventListener(type, (e) => {
    feedStuck = null;
    if (type !== 'keydown' || SCROLL_KEYS.has(e.key)) feedHold = null;
  }, { passive: true, capture: true });
}
$('feed').addEventListener('scroll', () => {
  const feed = $('feed');
  // On rotation WebKit can rewrap the feed and adjust scrollTop before
  // ResizeObserver sees the new width. Preserve an existing bottom pin
  // through that adjustment, but never pull a reader back to the end.
  const stuck = feedPinned && !feedHold && (feedStuck === 'end' ||
    (feedStuck !== null && Math.abs(feed.scrollTop - feedStuck) <= 1) ||
    ((document.body.dataset.layout === 'phone' || channel?.kind === 'voice') && observedFeedWidth > 0 && feed.offsetWidth !== observedFeedWidth));
  feedStuck = null;
  if (stuck && !nearBottom()) stickFeed();
  feedPinned = !feedHold && (stuck || nearBottom());
  if (feedPinned && feedView.pending) { feedView.pending = 0; markRead(); }
  else if (feedPinned) markRead();
  syncFeedBars();
  growFeed();
}, { passive: true });
// Scrolled near an end of the feed window's run with more rows past it:
// the run moves that way (one render at a time; renderFeed keeps the first
// row in view where it was).
// It turns back the other way only once the reader has moved that way since
// (a run short for a tall screen would otherwise move up, then down, then
// up again by itself), and it is not tried again every frame after a move
// that moved nothing (at the present with the run full).
let feedGrowing = false, feedGrew = null;
function growFeed() {
  if (feedGrowing || !store || feedWin.channel !== channel?.channel_id) return;
  const feed = $('feed');
  const way = feedWin.wants(feed);
  if (!way) return;
  const g = feedGrew;
  if (g && g.channel === feedWin.channel && g.way !== way && (way === 'down' ? feed.scrollTop <= g.top + 8 : feed.scrollTop >= g.top - 8)) return;
  if (way === 'up' && feedPinned && feedWin.atTail() && feedWin.end - feedWin.start >= feedWin.max) return;
  feedGrowing = true;
  const from = [feedWin.start, feedWin.end];
  feedWin.grow = way;
  renderFeed({ reuse: true }).catch(() => {}).finally(() => {
    feedGrowing = false;
    feedGrew = { way, top: feed.scrollTop, channel: feedWin.channel };
    if (feedWin.start !== from[0] || feedWin.end !== from[1]) requestAnimationFrame(growFeed);
  });
}
$('feed').addEventListener('load', () => { if (!keepHeld() && feedPinned) stickFeed(); }, true);
// A revealed spoiler keeps its place, so nothing scrolls: if it now runs
// past the end of the view, the reader is reading it and the feed no longer
// keeps to the bottom. The next arrival keeps what is in view in place and
// shows the jump to the present, instead of moving the reveal off screen.
$('feed').addEventListener('noise:revealed', () => {
  feedPinned = nearBottom();
  syncFeedBars();
});
window.addEventListener('focus', () => { if (feedPinned && channelSupportsChat(channel)) markRead(false, 'focus'); });
// Input in the window while the feed is readable: the reader is back at it.
for (const type of ['pointerdown', 'keydown', 'wheel', 'touchstart']) {
  window.addEventListener(type, () => {
    if (!readHeld || !feedReadable()) return;
    if (feedPinned && channelSupportsChat(channel)) markRead(false, 'input');
    else readHeld = false;
  }, { capture: true, passive: true });
}
// The hover toolbar lines up as if the feed had no scrollbar (mockup).
function syncScrollbar(feed = $('feed')) {
  const width = feed.offsetWidth - feed.clientWidth + 'px';
  if (feed.style.getPropertyValue('--feed-sb') !== width) feed.style.setProperty('--feed-sb', width);
  const badge = feed.querySelector('.newline span');
  if (badge) {
    const size = Math.ceil(badge.getBoundingClientRect().width) + 'px';
    if (feed.style.getPropertyValue('--new-width') !== size) feed.style.setProperty('--new-width', size);
  }
  const reply = feed.querySelector('.has-rp > .post-main');
  if (reply) {
    const focused = document.activeElement;
    feed.toggleAttribute('data-short-reply', reply.getBoundingClientRect().width < 480);
    if (focused?.closest('#feed .has-rp .hovbar') && !focused.getClientRects().length)
      focused.closest('.hovbar').lastElementChild?.focus({ preventScroll: true });
  }
}
new ResizeObserver(() => {
  observedFeedWidth = $('feed').offsetWidth;
  syncScrollbar();
  if (!keepHeld() && feedPinned) stickFeed();
}).observe($('feed'));
// Density changes the avatar column without changing the feed's width.
new MutationObserver(() => syncScrollbar()).observe(document.body, { attributeFilter: ['data-density'] });
document.fonts?.ready.then(() => { if (feedPinned) stickFeed(); });
// Messages are focusable; arrow keys move between them (one tab stop).
$('feed').addEventListener('keydown', (e) => {
  if (!['ArrowUp', 'ArrowDown'].includes(e.key) || e.altKey || e.defaultPrevented || e.target.closest('textarea, input, .hovbar')) return;
  const rows = [...$('feed').querySelectorAll('.post')];
  const at = rows.indexOf(e.target.closest?.('.post'));
  if (at < 0) return;
  const down = e.key === 'ArrowDown';
  const next = rows[at + (down ? 1 : -1)];
  if (next) { e.preventDefault(); next.focus(); return; }
  // At an end of the drawn run with more rows past it (rc.3 PERF-01): the
  // run moves that way, then focus goes on to the next row.
  if (down ? feedWin.atTail() : feedWin.atHead()) return;
  e.preventDefault();
  const key = rows[at].closest('#feed > [data-key]')?.dataset.key;
  feedWin.grow = down ? 'down' : 'up';
  renderFeed({ reuse: true }).then(() => {
    const now = [...$('feed').querySelectorAll('.post')];
    const from = now.findIndex((p) => p.closest('#feed > [data-key]')?.dataset.key === key);
    if (from >= 0) now[from + (down ? 1 : -1)]?.focus();
  }, () => {});
});
$('feed').addEventListener('focusin', (e) => {
  const row = e.target.closest?.('.post');
  if (!row) return;
  for (const other of $('feed').querySelectorAll('.post[tabindex="0"]')) if (other !== row) other.tabIndex = -1;
  row.tabIndex = 0;
});
// Shift+F10 or the context-menu key on a focused message (or on its hover
// toolbar) opens its More menu with focus on the first item, as the More
// button does: every message in the feed and every reply in the thread pane.
// The browser's own menu stays shut (Windows sends contextmenu after the
// key; the open menu has focus by then).
function messageMenuKey(e) {
  if (e.defaultPrevented || composing(e)) return;
  const row = e.target.closest?.('.post');
  if (!row || !(e.target === row || e.target.closest('.hovbar'))) return;
  // W242: Delete on a focused message (own: 5s Undo; other: confirmation);
  // Shift+Delete deletes at once without Undo or confirmation.
  if (e.key === 'Delete' && !e.ctrlKey && !e.altKey && !e.metaKey) {
    if (overlayOpen()) return;
    const cid = row.dataset.cid;
    if (!cid) return;
    const msg = currentMessage(cid);
    if (!msg || msg.message_id == null || sessionLocked) return;
    const isOwn = msg.author_id === settings?.me?.member_id;
    const isMod = !msg.kind && managesMessages(channel);
    if (!isOwn && !isMod) return;
    e.preventDefault();
    e.stopPropagation();
    confirmDelete(cid, row, e.shiftKey);
    return;
  }
  const menuKey = e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey && !e.ctrlKey && !e.altKey && !e.metaKey);
  if (!menuKey) return;
  const opens = [...row.querySelectorAll(':scope > .hovbar [aria-haspopup="menu"], :scope > .post-more')];
  const more = opens.find((b) => b.checkVisibility?.()) || opens[0];
  if (!more) return;
  e.preventDefault();
  e.stopPropagation();
  if ($('message-menu').matches(':popover-open') && $('message-menu').anchor === more) return;
  more.click();
}
for (const list of [$('feed'), $('thread-list')]) {
  list.addEventListener('keydown', messageMenuKey);
  list.addEventListener('contextmenu', feedContextMenu);
}
$('message-menu').addEventListener('contextmenu', (e) => e.preventDefault());
// Reply lines in the pane: one tab stop, Up and Down between them.
$('thread-list').addEventListener('keydown', (e) => {
  if (!['ArrowUp', 'ArrowDown'].includes(e.key) || e.target.closest('textarea, input, .hovbar')) return;
  const rows = [...$('thread-list').querySelectorAll('.post')];
  const at = rows.indexOf(e.target.closest?.('.post'));
  if (at < 0) return;
  const next = rows[at + (e.key === 'ArrowDown' ? 1 : -1)];
  if (next) { e.preventDefault(); next.focus(); }
});
$('thread-list').addEventListener('focusin', (e) => {
  const row = e.target.closest?.('.post');
  if (!row) return;
  for (const other of $('thread-list').querySelectorAll('.post[tabindex="0"]')) if (other !== row) other.tabIndex = -1;
  row.tabIndex = 0;
});
// Rail badges: DMs with something new, and mentions in this server's
// channels (shell.js draws them). Nothing private while locked.
function publishUnread() {
  const shown = new Map();
  for (const c of [...(settings?.channels || []).filter((c) => c.accessible), ...dmList]) {
    if (sessionLocked && (c.private || c.isDm)) continue;
    const s = stateOf(c.channel_id);
    if (s) shown.set(c.channel_id, s);
  }
  const open = chatVisible() ? channel?.channel_id : null;
  const { dms, mentions } = railCounts(shown, dmList.map((d) => d.channel_id), open);
  // The selected channel can still receive unread messages while Noise
  // is in the tray. Its read state, not the current layout, clears the dot.
  const unread = !!window.__noiseDesktop && [...shown.values()].some(state => unreadView(state).bold);
  window.dispatchEvent(new CustomEvent('noise:unread', { detail: { dms, mentions, unread } }));
}
function dayStamp(ms) {
  const d = new Date(ms);
  return d.getFullYear() + '-' + d.getMonth() + '-' + d.getDate();
}

// What every row shows beyond its own message: who you are, member names and
// roles, avatars and custom emoji. A change here rebuilds every row.
function feedContext() {
  return JSON.stringify([
    externalPreviews,
    settings?.me?.member_id, myName(), settings?.me?.rank, [...members], [...profiles],
    emojiCache?.list?.map((e) => [e.name, e.hash]) || [], !!store,
  ]);
}
const FOCUSABLE = 'button, a[href], textarea, input, select, [tabindex]';
// Patch the feed to `items` ({key, sig, content, build}) in place. A row
// whose signature is unchanged is the same DOM node afterwards, so focus,
// selection, open menus, playing media and object URLs survive routine
// updates. A row with an open editor, or the open More menu's button, is
// held as it is while only its reactions or layout change; when what it
// shows changes (`content`: its body, attachments or the quote it replies
// to) it is drawn again, an open editor moving into the new row with its
// draft, selection and focus. Focus inside a rebuilt row moves to the same
// control in its replacement. `onFocusLost` (the thread pane): when the
// row holding focus goes (deleted elsewhere), focus moves to the next
// surviving row, else the previous one, else where onFocusLost says.
// Suppress live-region announcements when populating or redrawing history
// (sign-in, channel switch, initial sync, scroll/jump, thread open, edits)
// so screen readers only announce genuinely new incoming messages. Wait two
// frames so the browser commits the accessibility tree with aria-live="off"
// before re-enabling polite announcements.
const quietLogs = new WeakMap();
function suppressLiveLog(list) {
  if (!list) return;
  const prev = quietLogs.get(list);
  if (prev) {
    cancelAnimationFrame(prev.f1);
    cancelAnimationFrame(prev.f2);
  }
  const state = { f1: 0, f2: 0 };
  quietLogs.set(list, state);
  list.setAttribute('aria-live', 'off');
  state.f1 = requestAnimationFrame(() => {
    state.f1 = 0;
    if (quietLogs.get(list) !== state) return;
    state.f2 = requestAnimationFrame(() => {
      state.f2 = 0;
      if (quietLogs.get(list) !== state) return;
      quietLogs.delete(list);
      list.setAttribute('aria-live', 'polite');
    });
  });
}
export function patchFeed(feed, items, { onFocusLost = null, quiet = false } = {}) {
  // A reaction, sync or edit may rebuild a message while the clip is
  // loading or playing. Retain the same controls and position only for
  // the identical attachment ID and content hash in this same feed.
  const redraw = (it, prior) => {
    const fresh = it.build();
    if (prior) for (const old of prior.querySelectorAll('.attachment')) {
      if (!old.videoKey) continue;
      const next = [...fresh.querySelectorAll('.attachment')].find(row => row.videoKey === old.videoKey);
      if (!next) continue;
      const player = old.querySelector('video');
      if (player && player.src === next.querySelector('video')?.src) next.replaceWith(old);
      else if (!player && old.classList.contains('is-loading') && !next.querySelector('video')) next.replaceWith(old);
    }
    return fresh;
  };
  const menu = $('message-menu');
  const menuAnchor = menu.matches(':popover-open') ? surfaceOpener(menu) : null;
  const held = (node) => !!menuAnchor && node.contains(menuAnchor);
  const old = new Map();
  // The rows drawn now by message id: an editor (and focus) belongs to its
  // message, not to a row key. The same message drawn under another key (a
  // window row that a snapshot brings back into the cache, `w:m:` to `m:`)
  // keeps its row.
  const byMessage = new Map();
  for (const node of feed.children) {
    if (node.dataset.key) old.set(node.dataset.key, node);
    if (node.feedMessage != null) byMessage.set(node.feedMessage, node);
  }
  const active = feed.contains(document.activeElement) ? document.activeElement : null;
  // The row holding focus (the feed's, or the thread pane's: one patcher).
  const activeRow = active ? [...feed.children].find((n) => n.dataset.key && n.contains(active)) || null : null;
  // If the row focus is in goes, focus goes to the row after it, else the
  // one before it, else the composer (in the thread pane: `onFocusLost`).
  const near = activeRow && nearRows(activeRow, feed);
  let refocus = null;
  // Rows with an open editor: never rebuilt, moved or detached while it is
  // open (an IME composition, the selection and its direction, focus and
  // undo live in its textarea). Re-keyed in place when the message changes
  // key; patched around the editor when what the row shows changes.
  const editing = new Set();
  const next = items.map((it) => {
    const node = old.get(it.key);
    const prior = (it.message != null && byMessage.get(it.message)) || node;
    const form = prior?.querySelector('.inline-edit-form');
    if (form) {
      if (prior.feedContent !== it.content) {
        if (quiet) suppressLiveLog(feed);
        const fresh = redraw(it, prior);
        const target = prior === activeRow && !form.contains(active) ? counterpart(prior, fresh, active) : null;
        patchAround(prior, fresh, form);
        prior.feedSig = it.sig;
        prior.feedContent = it.content;
        // Focus on a part that was redrawn moves to its counterpart, else by
        // the fallback order.
        if (!form.contains(active) && prior === activeRow && !active.isConnected) refocus = [prior, target];
      }
      prior.dataset.key = it.key;
      if (it.key.startsWith('w:')) prior.dataset.window = '';
      else delete prior.dataset.window;
      editing.add(prior);
      return prior;
    }
    if (node && prior === node && (node.feedSig === it.sig || (held(node) && node.feedContent === it.content))) return node;
    const fresh = redraw(it, prior);
    fresh.dataset.key = it.key;
    fresh.feedSig = it.sig;
    fresh.feedContent = it.content;
    fresh.feedMessage = it.message ?? null;
    carryJump(prior, fresh);
    if (prior && prior === activeRow) refocus = [fresh, active === prior ? null : counterpart(prior, fresh, active)];
    return fresh;
  });
  const keep = new Set(next);
  if (quiet && next.some((n) => n.parentNode !== feed)) suppressLiveLog(feed);
  for (const node of [...feed.children]) if (!keep.has(node)) node.remove();
  // Into order without moving a row being edited.
  placeChildren(feed, next, editing);
  // An open menu's or popover's opener as drawn now says it is expanded.
  syncSurfaceOpeners();
  if (refocus) {
    const [row, target] = refocus;
    // The control as drawn now, else the row's fallbacks (the row itself
    // when it was the row that had focus).
    const tail = onFocusLost ? [] : focusTail();
    if (!focusFirst(active === activeRow ? [row, ...tail] : [target, ...rowFallbacks(row), ...tail]) && onFocusLost) onFocusLost();
  } else if (activeRow && !activeRow.isConnected && (document.activeElement === document.body || !document.activeElement)) {
    const rows = [...(near?.next ?? []), ...(near?.prev ?? [])].map((key) => rowByKey(key, feed));
    if (onFocusLost) {
      // The thread pane: the next reply, the one before, else its reply box.
      if (focusFirst(rows)) {
        const row = document.activeElement;
        for (const other of feed.querySelectorAll('.post[tabindex="0"]')) if (other !== row) other.tabIndex = -1;
        row.tabIndex = 0;
      } else onFocusLost();
    } else focusFirst([...rows, ...focusTail()]);
  }
  rescueFocus();
}
// `parent`'s children become `list`, in order, without moving or detaching
// the nodes in `pinned`: nodes out of place before one go after it (and are
// placed from there).
function placeChildren(parent, list, pinned) {
  const keep = new Set(list);
  for (const n of [...parent.childNodes]) if (!keep.has(n)) n.remove();
  let cursor = parent.firstChild;
  for (const n of list) {
    if (n === cursor) { cursor = cursor.nextSibling; continue; }
    if (pinned.has(n) && n.parentNode === parent) {
      const between = [];
      for (let x = cursor; x && x !== n; x = x.nextSibling) between.push(x);
      n.after(...between);
      cursor = n.nextSibling;
      continue;
    }
    parent.insertBefore(n, cursor);
  }
}
// A row with an open editor takes what `fresh` (the same message, drawn
// now) shows, in place: its attributes and every part, except the editor,
// which stays where it is, untouched. An open menu or popover anchored in
// the row follows its opener's descriptor (surfaceOpened), and the parts'
// actions find the message by id when used, so no old part is kept.
function patchAround(row, fresh, form) {
  const main = form.parentElement, freshMain = fresh.querySelector('.post-main');
  const same = (from, to) => {
    for (const a of [...to.attributes]) if (a.name !== 'data-key' && !from.hasAttribute(a.name)) to.removeAttribute(a.name);
    for (const a of [...from.attributes]) if (a.name !== 'data-key') to.setAttribute(a.name, a.value);
  };
  same(fresh, row);
  const top = [...fresh.childNodes].map((n) => (n === freshMain ? main : n));
  if (!freshMain) top.push(main);
  placeChildren(row, top, new Set([main]));
  if (freshMain) {
    same(freshMain, main);
    placeChildren(main, [...freshMain.childNodes, form], new Set([form]));
  }
}
// The control in a redrawn row (or card) that matches the focused one in
// the old one: the same control key (`data-ctl`); a control without one,
// the same kind and label (a spoiler drawn in changes positions), or an
// unlabelled one, the same kind at the same place among those. None (the
// control is not drawn now): null, and the caller uses the fallback order
// (`rowFallbacks`), never another control that happens to sit there.
function counterpart(node, fresh, active) {
  if (active.dataset.ctl) return fresh.querySelector('[data-ctl="' + CSS.escape(active.dataset.ctl) + '"]');
  const label = active.getAttribute('aria-label');
  const kind = (el) => el.tagName === active.tagName && el.className === active.className;
  const same = [...fresh.querySelectorAll(FOCUSABLE)].filter(kind);
  if (label) {
    const labelled = same.filter((el) => el.getAttribute('aria-label') === label);
    return labelled.length === 1 ? labelled[0] : null;
  }
  return same[[...node.querySelectorAll(FOCUSABLE)].filter(kind).indexOf(active)] || null;
}

// ------------------------------------------------------- threads and pins
// Work package 6 (mockup parts: thrp and the chat thread row; the Host
// contract is in docs/ux-hillclimb/IMPLEMENTATION.md). Replies in a thread
// stay out of the feed; their root shows a thread row ("3 replies · Theo ·
// 2 min ago", an amber dot while replies are unread) and the thread opens
// in the side pane where Members sits, the channel staying in view. Below
// "regular" the pane is a modal drawer like Members; on phones a
// full-screen sheet. Pins: Pin / Unpin in a message's More menu (moderators
// and the owner, either member of a DM) and a Pinned list from the header.
const LIST_MENUS = [['head-threads', 'threads-menu'], ['head-pins', 'pins-menu']];
const channelById = (id) => [...(settings?.channels || []), ...dmList].find((x) => x.channel_id === id) || null;
const channelLabel = (c) => c ? (c.isDm || c.peer_id != null ? '@' : '#') + c.name : 'this channel';
const authorName = (id) => id === settings?.me?.member_id ? (myName() || 'You') : (members.get(id) || 'Former member');
// What a message shows, named in a line (messageGist): its words, or "GIF",
// "Image", "Link to …", a file's name for a message without words of its own.
function gistOf(m) {
  const blocks = parseMarkdown(m?.body || '');
  return messageGist({ text: visibleText(blocks), links: visibleLinks(blocks), files: m?.attachments || [] });
}
// The title a thread goes by: its root's first clause, spoilers concealed;
// a root that is only a GIF, image, link or file goes by what it is.
function rootTitle(root) {
  const gist = gistOf(root);
  return (gist.kind === 'text' ? threadTitle(gist.text) : gist.text) || 'Message';
}
// A small picture of what a title names (a GIF's or image's), or null.
function gistThumb(m) {
  const gist = gistOf(m);
  let src = null;
  if (externalPreviews && (gist.kind === 'gif' || gist.kind === 'image') && gist.link) src = gist.link;
  else if (gist.kind === 'image' && gist.file) {
    const key = fileKey(gist.file);
    const blob = gist.file.blob ?? historyFiles.held(key);
    if (blob) src = historyFiles.url(blob, 'img|' + key);
  }
  if (!src) return null;
  const img = document.createElement('img');
  img.className = 'title-thumb';
  img.alt = '';
  img.loading = 'lazy';
  img.referrerPolicy = 'no-referrer';
  img.src = src;
  img.onerror = () => img.remove();
  return img;
}
// Paints a title (and its picture) into `el` when it changed.
function paintTitle(el, m, title = rootTitle(m)) {
  const thumb = gistThumb(m);
  const sig = title + '|' + (thumb?.src ?? '');
  if (el.dataset.sig === sig) return;
  el.dataset.sig = sig;
  el.replaceChildren(...(thumb ? [thumb] : []), document.createTextNode(title));
}

// The thread row under a root (mockup .thr): a button that opens the pane.
function threadInfo(channelId, m, replies) {
  if (!canHaveThread(m)) return null;
  const summary = threadSummary(m, replies.get(m.seq) || []);
  return summary ? { summary, unread: !!threadEntry(channelId, m.seq) } : null;
}
// A thread's unread entry: from the channel's read state (`threads`), or,
// for a root the state leaves out (`threads_more`: past its 50), from the
// host's `thread_state` or the last `mark_thread_read` reply. A read in
// flight hides it.
function threadEntry(c, root) {
  const s = stateOf(c);
  const listed = threadUnread(s, root);
  if (listed || !s?.threads_more) return listed;
  const t = threadExtra.get(c + ':' + root);
  if (!t || !(t.unread > 0 || t.mentions > 0)) return null;
  return (pendingThreadRead.get(c)?.get(root) ?? -1) >= t.latest_seq ? null : t;
}
// Asks the host for an omitted root's state (opening its thread).
async function fetchThreadState(current, c, root) {
  try {
    const t = await current.host('history', { op: 'thread_state', channel_id: c, root_seq: root });
    if (current !== store || !t || t.root_seq !== root) return;
    threadExtra.set(c + ':' + root, t);
    if (threadView.channel === c && threadView.root === root && threadView.newAfter == null && t.unread > 0) {
      threadView.newAfter = t.last_read_seq;
      drawThreadPane();
    }
    paintThreadRows();
    markThreadRead();
  } catch {
    // Nothing known: the pane opens without "new" and marks nothing.
  }
}
// What rebuilds a thread row; its unread dot and "2 min ago" are painted in
// place (paintThreadRow).
const threadSig = (t) => t && [t.summary.count, t.summary.lastSeq, t.summary.lastAt, t.summary.lastAuthor];
function threadRow(msg, thread) {
  const b = element('button', '', 'thr');
  b.type = 'button';
  b.dataset.root = String(msg.seq);
  // Focus stays on it when its row is redrawn (its label changes with the
  // count: `counterpart` finds it by this).
  b.dataset.ctl = 'thread-row';
  b.setAttribute('aria-controls', 'thread-pane');
  const dot = element('span', '', 'thr-u');
  dot.title = 'Unread replies';
  dot.setAttribute('aria-hidden', 'true');
  b.append(svgUse('thread', 'xs'), element('b', '', 'thr-count'), element('span', '', 'thr-meta'), dot);
  paintThreadRow(b, thread);
  b.onclick = () => openThread(msg.seq, b);
  return b;
}
function paintThreadRow(b, thread) {
  b.thread = thread;
  const { summary, unread } = thread;
  const count = replyCount(summary.count), who = authorName(summary.lastAuthor), when = ago(summary.lastAt);
  const meta = who + ' · ' + when;
  const [, countEl, metaEl, dot] = b.children;
  if (countEl.textContent !== count) countEl.textContent = count;
  if (metaEl.textContent !== meta) metaEl.textContent = meta;
  dot.hidden = !unread;
  b.classList.toggle('is-unread', unread);
  const label = count + ', last from ' + who + ' ' + when + (unread ? ', unread replies' : '') + '. Open thread';
  if (b.getAttribute('aria-label') !== label) b.setAttribute('aria-label', label);
  b.setAttribute('aria-expanded', String(threadView.root === Number(b.dataset.root) && threadView.channel === channel?.channel_id));
}
function paintThreadRows() {
  const c = channel?.channel_id;
  if (c == null || threadData.channel !== c) return;
  for (const b of $('feed').querySelectorAll('.thr[data-root]')) {
    if (b.thread) paintThreadRow(b, { summary: b.thread.summary, unread: !!threadEntry(c, Number(b.dataset.root)) });
  }
}
// Read states moved (readChanged): thread rows, an open Threads list, and
// the open thread's read.
function syncThreadUnread() {
  paintThreadRows();
  drawThreadsMenu();
  markThreadRead();
}
// "2 min ago" moves on by itself.
setInterval(() => { if (!document.hidden && store) paintThreadRows(); }, 60_000);

// The pane covers the feed below "regular" (a drawer, or the phone sheet):
// the feed is not being read then, and what it covers is inert.
function threadCovers() {
  return threadView.root != null && PEOPLE_DRAWER.includes(currentLayout());
}
function threadReadable() {
  return threadView.root != null && !!store && !sessionLocked && threadView.channel === channel?.channel_id &&
    !$('thread-pane').hidden && document.body.dataset.navOpen !== 'true' && document.body.dataset.peopleOpen !== 'true' &&
    !overlayOpen() && document.hasFocus() && !document.hidden;
}
const threadKey = (c = threadView.channel, root = threadView.root) => (store?.p ?? '') + ':' + c + ':' + root;
function keepThreadDraft() {
  if (threadView.root == null) return;
  const text = $('thread-message').value;
  if (text) threadDrafts.set(threadKey(), text);
  else threadDrafts.delete(threadKey());
}
// Opens root `rootSeq`'s thread (a new one opens empty; its first reply
// starts it). `from`: where focus goes back to when it closes.
function openThread(rootSeq, from = null, { at = null, returnList = null } = {}) {
  if (!store || sessionLocked || !channelSupportsChat(channel)) return;
  const c = channel.channel_id;
  const root = threadData.channel === c ? threadRootOf(rootSeq) : null;
  if (!canHaveThread(root)) { status('That message is no longer available.'); return; }
  // Search has the members pane's place too: asked for from a result, search
  // closes staying at the result (as Enter does), then the thread opens.
  if (search.covers()) {
    search.close(true).then(() => { if (!search.covers()) openThread(rootSeq, from, { at, returnList }); });
    return;
  }
  if (threadView.root === rootSeq && threadView.channel === c) {
    if (at != null) { threadView.at = at; threadView.placed = false; drawThreadPane(); return; }
    $('thread-message').focus({ preventScroll: true });
    return;
  }
  keepThreadDraft();
  releaseThreadMarks();
  if (clipJob?.id === threadKey()) cancelCompression();
  const entry = threadEntry(c, rootSeq);
  if (!entry && stateOf(c)?.threads_more) fetchThreadState(store, c, rootSeq);
  const replies = threadRepliesOf(rootSeq);
  threadView = { ...closedThread(), channel: c, root: rootSeq, from: from || document.activeElement, newAfter: entry ? entry.last_read_seq : null, latest: replies.at(-1)?.seq ?? 0, at,
    returnList, fromWindow: !threadData.feed.some((m) => m.seq === rootSeq) };
  const input = $('thread-message');
  input.value = threadDrafts.get(threadKey()) || '';
  closeThreadLists();
  threadComp.saved = null;
  $('thread-list').replaceChildren();
  $('thread-pane').hidden = false;
  document.body.dataset.threadOpen = 'true';
  drawDraftFiles();
  // Members give way at wide widths; a drawer (channels, members) closes.
  setDrawer();
  drawThreadPane();
  paintThreadRows();
  readChanged();
  // Opened on a reply (a search result): focus stays on it (drawThreadPane).
  if (at == null || !$('thread-list').contains(document.activeElement)) (input.disabled ? $('thread-close') : input).focus({ preventScroll: true });
  markThreadRead();
}
// Closes the pane. Its draft stays (per thread); focus goes back to what
// opened it, else the root's thread row, the root, or the composer.
function closeThread({ focus = true } = {}) {
  if (threadView.root == null) return;
  keepThreadDraft();
  const pane = $('thread-pane');
  const { from, root, channel: c, returnList } = threadView;
  const had = pane.contains(document.activeElement);
  for (const editor of [...openEditors]) if (editor.form && pane.contains(editor.form)) editor.park();

  if (clipJob?.id === threadKey()) cancelCompression();
  threadView = closedThread();
  releaseThreadMarks();
  pane.hidden = true;
  document.body.dataset.threadOpen = 'false';
  $('thread-list').replaceChildren();
  $('thread-title').replaceChildren();
  delete $('thread-title').dataset.sig;
  $('thread-message').value = '';
  closeThreadLists();
  threadComp.saved = null;
  drawDraftFiles();
  setDrawer(document.body.dataset.navOpen === 'true' ? 'nav' : document.body.dataset.peopleOpen === 'true' ? 'people' : null);
  paintThreadRows();
  readChanged();
  if (!focus || !(had || document.activeElement === document.body)) return;
  const usable = (el) => !!el && el.isConnected && !el.closest('[inert], [hidden]') && el.checkVisibility?.() !== false;
  const here = c === channel?.channel_id ? $('feed') : null;
  if (returnList && here && currentLayout() === 'phone' && !sessionLocked) {
    openThreadsMenu(usable(from) ? from : $('head-more'));
    const menu = $('threads-menu');
    menu.scrollTop = returnList.scroll;
    menu.querySelector('[data-key="t:' + root + '"] button')?.focus({ preventScroll: true });
    return;
  }
  const back = [from, here?.querySelector('.thr[data-root="' + root + '"]'), here?.querySelector('[data-seq="' + root + '"]'), $('message')].find(usable);
  back?.focus({ preventScroll: true });
}
// The pane, from the last renderFeed: the replies (one line each, name
// first), "new" on the first unread reply, queued replies with their outbox
// state, and the reply box.
function drawThreadPane() {
  if (threadView.root == null || threadData.channel !== threadView.channel) return;
  const pane = $('thread-pane');
  const root = threadRootOf(threadView.root);
  if (threadData.locked || !root) {
    const focus = pane.contains(document.activeElement);
    // Its first message went (deleted or expired): the thread went with it.
    // A root only a search window showed goes with the window, unsaid.
    const windowGone = threadView.fromWindow && !contextWindow.open(threadView.channel);
    if (!root && !threadData.locked && !windowGone) {
      const why = threadView.gone ?? (threadView.expires != null && Date.now() >= threadView.expires - 1000 ? 'expired' : null);
      status(why === 'expired' ? 'This thread’s first message expired, and its replies with it.'
        : why === 'deleted' ? 'This thread’s first message was deleted, and its replies with it.'
        : 'This thread’s first message is no longer available.');
    }
    closeThread({ focus });
    return;
  }
  paintTitle($('thread-title'), root);
  // When the root would expire (the store's retention clock), to say so.
  threadView.expires = root.expires ?? null;
  const me = settings.me.member_id;
  const replies = threadRepliesOf(root.seq);
  const latest = replies.at(-1)?.seq ?? 0;
  let threadArrived = false;
  if (latest > threadView.latest) {
    // Replies that arrive while the pane is not being read are new.
    const arrivedCount = replies.filter((r) => r.seq > threadView.latest && r.author_id !== me).length;
    threadArrived = arrivedCount > 0 && arrivedCount <= MAX_LIVE_ANNOUNCE;
    if (arrivedCount && !threadReadable() && threadView.newAfter == null) threadView.newAfter = threadView.latest;
    threadView.latest = latest;
  }
  const firstNew = firstNewReply(replies, threadView.newAfter, me);
  const list = $('thread-list');
  const atEnd = list.scrollHeight - list.scrollTop - list.clientHeight < 48;
  const ctx = threadData.ctx;
  const items = replies.map((m) => ({
    key: rowKey(m),
    message: m.message_id ?? null,
    sig: JSON.stringify([ctx, m.seq, m.created_at_ms, m.body, m.edited_at_ms, m.reactions, (m.attachments || []).map((f) => [f.attachment_id, f.sha256, !!f.blob]), roleLabelFor(m.author_id), m === firstNew]),
    content: JSON.stringify([contentSig(m), heldBytes(m)]),
    build: () => messageRow(m, { inThread: true, isNew: m === firstNew }),
  }));
  for (const item of threadData.outbox.filter((o) => o.thread_root_seq === root.seq).sort((a, b) => a.created - b.created)) {
    const pseudo = { author_id: me, created_at_ms: item.created, body: item.body };
    items.push({
      key: 'o:' + item.id,
      sig: JSON.stringify([ctx, item.state, item.reason, item.body, navigator.onLine]),
      content: JSON.stringify([item.body]),
      build: () => messageRow(pseudo, { item, inThread: true }),
    });
  }
  if (!items.length) items.push({ key: 'empty', sig: 'empty', build: () => element('p', 'No replies yet. Your reply starts the thread.', 'thread-empty') });
  // The opening message scrolls with the replies. Reuse the rich renderer
  // and media keys without making a second editable copy of the feed row.
  if (threadDocked()) {
    const target = root.reply_to_seq == null ? null : threadData.feed.find(m => m.seq === root.reply_to_seq);
    items.unshift({
      key: 'opening',
      sig: JSON.stringify([ctx, contentSig(root), heldBytes(root), root.edited_at_ms, root.reactions, target?.body, roleLabelFor(root.author_id)]),
      build() {
        const row = messageRow(root, { inThread: true, bySeq: target ? new Map([[target.seq, target]]) : undefined });
        const opening = element('section', '', 'thread-opening');
        opening.setAttribute('aria-label', 'Opening message');
        opening.append(...row.querySelectorAll(':scope > :is(.rp, .post-main)'));
        return opening;
      },
    }, { key: 'count', sig: String(replies.length), build: () => element('div', replyCount(replies.length), 'thread-count') });
  }
  // A reply deleted elsewhere while focused: the next reply, the one
  // before, else the reply box.
  const quiet = !threadView.placed || !threadArrived || list.childElementCount === 0;
  patchFeed(list, items, { quiet, onFocusLost: () => ($('thread-message').disabled ? $('thread-close') : $('thread-message')).focus({ preventScroll: true }) });
  // Place the reader after fitting a restored draft and its toolbar. The
  // narrow touch layout can change the visible list height by a full row.
  gateThreadComposer();
  syncThreadSend();
  fitReplyTools();
  threadView.rendered = latest;
  const posts = [...list.querySelectorAll('.post')];
  if (posts.length && !list.querySelector('.post[tabindex="0"]')) posts.at(-1).tabIndex = 0;
  // Opened at the first new reply (or the end); after that it follows the
  // end while the reader is there.
  if (!threadView.placed) {
    threadView.placed = true;
    // Opened from a search result in the thread: on that reply, marked and
    // focused (as a result in the feed is).
    const found = threadView.at == null ? null : list.querySelector('.post[data-seq="' + Number(threadView.at) + '"]');
    const mark = list.querySelector('.thr-new')?.closest('.post');
    if (found) {
      for (const other of list.querySelectorAll('.post[tabindex="0"]')) if (other !== found) other.tabIndex = -1;
      found.tabIndex = 0;
      markJumped(found, false);
      found.focus({ preventScroll: true });
    } else list.scrollTop = mark ? Math.max(0, mark.getBoundingClientRect().top - list.getBoundingClientRect().top + list.scrollTop - cssPx('--sp-4', 8)) : list.scrollHeight;
  } else if (atEnd) list.scrollTop = list.scrollHeight;
  threadView.followEnd = list.scrollHeight - list.scrollTop - list.clientHeight <= 1;
  markThreadRead();
}
// The open thread is read while the pane is being read: up to its newest
// reply, once the host's state says something in it is unread.
function markThreadRead() {
  if (!threadReadable() || threadData.channel !== threadView.channel) return;
  const c = threadView.channel, root = threadView.root;
  if (revokedChannels.has(c) || lapsedChannels.has(c)) return;
  const entry = threadEntry(c, root);
  if (!entry) return;
  // A failed mark waits out its backoff (the dot shows meanwhile).
  if (threadMarkTimer !== null) return;
  const seq = threadView.rendered ?? 0;
  if (seq <= (entry.last_read_seq ?? 0)) return;
  let reads = pendingThreadRead.get(c);
  if ((reads?.get(root) ?? -1) >= seq) return;
  if (!reads) pendingThreadRead.set(c, (reads = new Map()));
  reads.set(root, seq);
  readChanged();
  sendThreadMarks(store, c, root);
}
// Each open pane owns its request and retry. A replacement pane can mark
// immediately, even while the old request is still in flight.
function releaseThreadMarks() {
  threadPaneGeneration++;
  clearTimeout(threadMarkTimer);
  threadMarkTimer = null;
  threadMarkTries = 0;
  sendingThreadMark = false;
  pendingThreadRead.clear();
}
async function sendThreadMarks(current, c, root) {
  if (sendingThreadMark) return;
  sendingThreadMark = true;
  const generation = threadPaneGeneration;
  const isOpen = () => current === store && !sessionLocked && generation === threadPaneGeneration &&
    threadView.channel === c && threadView.root === root;
  let sent = -1;
  try {
    while (isOpen()) {
      const seq = pendingThreadRead.get(c)?.get(root);
      if (seq == null || seq <= sent) break;
      sent = seq;
      const gen = accessGen;
      const reply = await current.host('history', { op: 'mark_thread_read', channel_id: c, root_seq: root, seq });
      if (!isOpen()) return;
      threadMarkTries = 0;
      if (reply?.thread?.root_seq === root) threadExtra.set(c + ':' + root, reply.thread);
      applyReadStates([reply?.read], { gen });
    }
  } catch {
    if (!isOpen()) return;
    pendingThreadRead.delete(c);
    threadMarkTimer = setTimeout(() => {
      if (!isOpen()) return;
      threadMarkTimer = null;
      markThreadRead();
    }, Math.min(30_000, 1000 * 2 ** threadMarkTries++));
    readChanged();
  } finally {
    if (generation === threadPaneGeneration) sendingThreadMark = false;
  }
}
// A state from the host: the thread reads it covers are confirmed (the
// thread has nothing unread, or its marker is at or past the read).
function settleThreadReads(s) {
  const reads = pendingThreadRead.get(s.channel_id);
  if (!reads) return;
  for (const [root, seq] of [...reads]) {
    const t = (Array.isArray(s.threads) ? s.threads : []).find((x) => x?.root_seq === root);
    if (!t || t.last_read_seq >= seq) reads.delete(root);
  }
  if (!reads.size) pendingThreadRead.delete(s.channel_id);
}

// The reply box: Enter sends, Shift+Enter starts a new line, Esc closes the
// pane (the draft stays). Replies go through the outbox like any message.
// Ruling (WP6 review 1): the send button exists for a coarse pointer only
// (touch has no Enter); with a fine pointer the box sends with Enter, as
// the mockup draws it, and never shows the button.
let threadSending = false;
const coarsePointer = matchMedia('(pointer: coarse)');
const threadDocked = () => ['wide', 'regular'].includes(currentLayout());
function syncThreadSend() {
  const input = $('thread-message'), send = $('thread-send');
  const files = fileDrafts.get(threadKey()) || [];
  const has = !!input.value.trim() || !!files.length;
  send.hidden = !coarsePointer.matches || (!threadDocked() && !has);
  send.disabled = !has || input.disabled || threadSending || filesBlocked(files, threadKey());
}
// Measure the actual draft area, including the current font, tool widths,
// Send and padding. Only a width/pointer change can move these controls.
let replyWidth = '';
function fitReplyTools() {
  const form = $('thread-form'), width = form.getBoundingClientRect().width;
  if (!width) return;
  const docked = threadDocked(), touch = coarsePointer.matches;
  const key = [width, docked, touch].join('/');
  if (key === replyWidth) return;
  replyWidth = key;
  const input = $('thread-message');
  form.removeAttribute('data-stacked');
  const style = getComputedStyle(input);
  const writing = input.getBoundingClientRect().width - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
  form.toggleAttribute('data-stacked', writing < (docked ? 150 : 96));
}
const threadListBox = $('thread-list');
threadListBox.addEventListener('scroll', () => {
  threadView.followEnd = threadListBox.scrollHeight - threadListBox.scrollTop - threadListBox.clientHeight <= 1;
});
new ResizeObserver(() => {
  if (threadView.root != null && threadView.followEnd) threadListBox.scrollTop = threadListBox.scrollHeight;
}).observe(threadListBox);
new ResizeObserver(fitReplyTools).observe($('thread-form'));
document.fonts.addEventListener('loadingdone', () => { replyWidth = ''; fitReplyTools(); });
coarsePointer.addEventListener('change', () => { syncThreadSend(); fitReplyTools(); });
window.addEventListener('noise:layout', () => {
  if (threadView.root != null) drawThreadPane();
});
// The reply box has the channel composer's tools (owner feedback rc.4):
// files, emoji, GIFs, slash commands and @mentions. A command that would take you
// out of the thread (to a voice room or a stream) is listed greyed, saying
// so; the rest run as they do from the channel.
const threadComp = {
  input: () => $('thread-message'), slashPop: () => $('thread-slash-pop'), mentionPop: () => $('thread-mention-pop'), optPrefix: 'thread-',
  slash: { items: [], at: -1 }, mention: { items: [], at: 0, start: -1, closedAt: null }, saved: null,
  changed() { syncThreadSend(); },
  submit: () => $('thread-form').requestSubmit(),
  blocked: (c) => (c.action === 'join' || c.action === 'watch' ? 'Leaves the thread: use it from the channel' : null),
};
// The draft Commands set aside comes back when the list closes without a
// command, or after the command ran.
function restoreThreadDraft() {
  const saved = threadComp.saved;
  threadComp.saved = null;
  if (saved == null) return;
  const input = $('thread-message');
  input.value = saved;
  input.setSelectionRange(saved.length, saved.length);
  syncThreadSend();
}
const closeThreadLists = () => { closeSlash(threadComp); closeMention(threadComp); };
$('thread-message').oninput = () => {
  const value = $('thread-message').value;
  if (/^\/[a-z]*$/i.test(value)) { if (!slashOpen(threadComp)) threadComp.slash.at = -1; drawSlash(threadComp); }
  else if (slashOpen(threadComp)) closeSlash(threadComp);
  if (threadComp.mention.closedAt !== value) threadComp.mention.closedAt = null;
  drawMention(threadComp);
  if (!value.startsWith('/')) threadComp.saved = null;
  syncThreadSend();
};
$('thread-message').addEventListener('keyup', (e) => {
  if (['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key)) drawMention(threadComp);
});
$('thread-message').addEventListener('click', () => drawMention(threadComp));
$('thread-message').addEventListener('blur', () => leaveComposer(threadComp));
// A virtual keyboard can send a line break without a useful keydown.
// Both paths honour the same suggestions, composition and Shift+Enter.
function acceptReturn(input, comp) {
  if (mentionOpen(comp)) { completeMention(comp); return; }
  if (slashOpen(comp)) {
    if (completeSlash(true, comp)) return;
    closeSlash(comp);
  }
  input.form.requestSubmit();
}
installFormatting();
for (const [input, comp] of [[$('message'), undefined], [$('thread-message'), threadComp]]) {
  input.setAttribute('aria-keyshortcuts', [input.getAttribute('aria-keyshortcuts'), ...FORMATTING.map(x => ariaKeys(x.keys))].filter(Boolean).join(' '));
  let shifted = false;
  input.addEventListener('keydown', (e) => { shifted = e.key === 'Enter' && e.shiftKey; });
  input.addEventListener('keyup', () => { shifted = false; });
  input.addEventListener('blur', () => { shifted = false; });
  input.addEventListener('beforeinput', (e) => {
    if (currentLayout() !== 'phone' || shifted || !e.cancelable || e.defaultPrevented || composing(e)) return;
    if (e.inputType !== 'insertParagraph' && e.inputType !== 'insertLineBreak') return;
    e.preventDefault();
    acceptReturn(input, comp);
  });
}
$('thread-message').onkeydown = (e) => {
  if (composing(e)) return;
  const input = $('thread-message');
  if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); if (!e.repeat) acceptReturn(input, threadComp); return; }
  if (mentionOpen(threadComp)) {
    const m = threadComp.mention;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      m.at = (m.at + (e.key === 'ArrowDown' ? 1 : -1) + m.items.length) % m.items.length;
      drawMention(threadComp);
      return;
    }
    if (e.key === 'Tab' && !e.shiftKey) { e.preventDefault(); completeMention(threadComp); return; }
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); m.closedAt = input.value; closeMention(threadComp); return; }
  }
  if (slashOpen(threadComp)) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); moveSlash(e.key === 'ArrowDown' ? 1 : -1, threadComp); drawSlash(threadComp); return; }
    if (e.key === 'Tab' && !e.shiftKey) {
      const value = slashCompletion(threadComp);
      if (value != null && value !== input.value) { e.preventDefault(); completeSlash(false, threadComp); } else closeSlash(threadComp);
      return;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      closeSlash(threadComp);
      if (/^\/[a-z]*$/i.test(input.value)) restoreThreadDraft();
      return;
    }
  }
};
function openThreadCommands() {
  const input = $('thread-message');
  if (input.disabled) return;
  if (!input.value.startsWith('/')) {
    threadComp.saved = input.value;
    input.value = '/';
  }
  input.focus();
  input.setSelectionRange(input.value.length, input.value.length);
  threadComp.slash.at = -1;
  if (!slashMatches(input.value).length) input.value = '/';
  drawSlash(threadComp);
  syncThreadSend();
};
$('thread-emoji').addEventListener('click', (e) => {
  openEmojiPicker(e.currentTarget, (token) => {
    const input = $('thread-message');
    if (!input || input.disabled) return;
    const start = input.selectionStart ?? input.value.length, end = input.selectionEnd ?? input.value.length;
    input.focus();
    input.setRangeText(token, start, end, 'end');
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
});
$('thread-gif').addEventListener('click', (e) => openGifPicker(e.currentTarget, { send: sendThreadQuick, thread: true }));
// A GIF picked in the thread: a reply of its own, the text being written
// stays.
async function sendThreadQuick(text) {
  const current = store, c = threadView.channel, root = threadView.root;
  if (!current || sessionLocked || root == null || c !== channel?.channel_id) return;
  try {
    await current.queue(c, text, [], { thread_root_seq: root });
    if (current !== store) return;
    if (threadView.root === root && threadView.channel === c) {
      threadView.newAfter = null;
      const list = $('thread-list');
      list.scrollTop = list.scrollHeight;
    }
    if (navigator.onLine) await current.syncOne(c);
  } catch (err) {
    handleError(err, current);
  }
}
$('thread-form').onsubmit = async (e) => {
  e.preventDefault();
  closeThreadLists();
  const input = $('thread-message');
  let body = input.value;
  const current = store, c = threadView.channel, root = threadView.root, key = threadKey();
  const files = fileDrafts.get(key) || [];
  if ((!body.trim() && !files.length) || input.disabled || threadSending || !store || sessionLocked ||
      root == null || c !== channel?.channel_id || filesBlocked(files, key)) return;
  // A command: an action runs (the box clears once it did what it says); a
  // text command becomes the reply.
  const command = parseSlash(body);
  if (command) {
    const { command: cmd, args } = command;
    const why = cmd.needs || threadComp.blocked(cmd);
    if (why) { status('/' + cmd.name + ': ' + why + '.'); return; }
    if (cmd.action) {
      threadSending = true;
      syncThreadSend();
      let done = false;
      try { done = await runSlash(cmd, args, input); } finally { threadSending = false; syncThreadSend(); }
      if (done && store === current && input.value === body && threadView.root === root) {
        input.value = '';
        restoreThreadDraft();
        syncThreadSend();
      }
      return;
    }
    body = cmd.text(args);
    if (!body && !files.length) { status('Usage: /' + cmd.name + ' ' + cmd.args); return; }
  }
  const typed = input.value;
  threadSending = true;
  syncThreadSend();
  try {
    await current.queue(c, body, files, { thread_root_seq: root });
    if (current !== store || sessionLocked) return;
    removeQueuedFiles(key, files);
    if (threadDrafts.get(key) === typed) threadDrafts.delete(key);
    if (threadView.root === root && threadView.channel === c) {
      drawDraftFiles();
      if (input.value === typed) { input.value = ''; if (command) restoreThreadDraft(); }
      // Sending reads the thread and brings it to its end.
      threadView.newAfter = null;
      const list = $('thread-list');
      list.scrollTop = list.scrollHeight;
    }
    threadSending = false;
    syncThreadSend();
    if (navigator.onLine) await current.syncOne(c);
  } catch (err) {
    handleError(err, current);
  } finally {
    threadSending = false;
    syncThreadSend();
  }
};
$('thread-close').onclick = () => closeThread();
$('thread-scrim').onclick = () => closeThread();
// Esc anywhere in the pane closes it (an editor, menu or picker open in it
// takes the key first).
$('thread-pane').addEventListener('keydown', (e) => {
  if (e.key !== 'Escape' || e.defaultPrevented || overlayOpen()) return;
  e.preventDefault();
  e.stopPropagation();
  closeThread();
});
// As a drawer or sheet the pane is modal: Tab wraps inside it.
$('thread-pane').addEventListener('keydown', (e) => {
  if (e.key !== 'Tab' || !threadCovers()) return;
  const stops = [...$('thread-pane').querySelectorAll(FOCUSABLE)].filter((el) => !el.disabled && el.tabIndex >= 0 && el.checkVisibility());
  if (!stops.length) return;
  const at = stops.indexOf(document.activeElement);
  if (e.shiftKey && at <= 0) { e.preventDefault(); stops.at(-1).focus(); }
  else if (!e.shiftKey && at === stops.length - 1) { e.preventDefault(); stops[0].focus(); }
});
// Reading the pane: focus or a click in it, the window coming back.
$('thread-pane').addEventListener('focusin', () => markThreadRead());
$('thread-pane').addEventListener('pointerdown', () => markThreadRead());
window.addEventListener('focus', () => markThreadRead());
window.addEventListener('noise:layout', () => { readChanged(); markThreadRead(); });

// The Threads and Pinned lists: popover dialogs under their header button
// (or under More, where the header folds them). Up and Down (Home, End)
// move between entries, Left and Right between a pin's Jump and Unpin,
// Enter opens, Esc closes and focus goes back to the button.
function openListMenu(id, anchor) {
  const menu = $(id);
  if (!store || sessionLocked || !channelSupportsChat(channel)) return;
  if (menu.matches(':popover-open') && menu.channelId === channel.channel_id) { menu.hidePopover(); return; }
  menu.channelId = channel.channel_id;
  menu.anchor = anchor;
  delete menu.dataset.drawn;
  if (id === 'pins-menu') pinsFetch = null;
  // The surface manager's opener is the button it opened from (where focus
  // goes back to), not whatever had focus (a click from code).
  menu.surfaceSource = anchor instanceof HTMLElement ? anchor : null;
  menu.showPopover();
  for (const [button, list] of LIST_MENUS) if (list === id) $(button).setAttribute('aria-expanded', String(anchor === $(button)));
  if (id === 'threads-menu') drawThreadsMenu(); else drawPinsMenu();
  menu.tabIndex = -1;
  (menu.querySelector('.list-row button') || (currentLayout() === 'phone' && menu.querySelector('.list-close')) || menu).focus();
}
function openThreadsMenu(anchor) { openListMenu('threads-menu', anchor); }
function openPinsMenu(anchor) { openListMenu('pins-menu', anchor); }
function placeListMenu(menu) {
  if (!menu.matches(':popover-open') || !menu.anchor) return;
  if (currentLayout() === 'phone') {
    menu.style.removeProperty('left');
    menu.style.removeProperty('top');
    return;
  }
  const r = menu.anchor.getBoundingClientRect();
  const edge = cssPx('--pop-edge', 8);
  menu.style.left = Math.max(edge, Math.min(r.right - menu.offsetWidth, innerWidth - menu.offsetWidth - edge)) + 'px';
  menu.style.top = Math.max(edge, Math.min(r.bottom + cssPx('--pop-gap', 6), innerHeight - menu.offsetHeight - edge)) + 'px';
}
// Closed, a list keeps nothing (decision 11: its rows show message text).
function closeListMenu(id) {
  const menu = $(id);
  try { if (menu.matches(':popover-open')) menu.hidePopover(); } catch {}
  menu.replaceChildren();
  menu.channelId = null;
  menu.anchor = null;
  delete menu.dataset.drawn;
  if (id === 'pins-menu') { pinsFetch = null; goneSeqs = new Set(); clearTimeout(pinsRefresh); }
}
// Draws `rows` ({ key, build }) into a list unless nothing changed; focus
// stays on the same entry and control (or the one in its place).
function fillListMenu(menu, sig, head, rows, foot) {
  if (menu.dataset.drawn === sig) return;
  const focused = document.activeElement?.closest?.('.list-row');
  const key = focused && menu.contains(focused) ? focused.dataset.key : null;
  const part = key ? [...focused.querySelectorAll('button')].indexOf(document.activeElement) : -1;
  const at = key ? [...menu.querySelectorAll('.list-row')].indexOf(focused) : -1;
  const list = element('div', '', 'list-rows');
  list.setAttribute('role', 'list');
  for (const r of rows) {
    const row = r.build();
    row.dataset.key = r.key;
    row.setAttribute('role', 'listitem');
    list.append(row);
  }
  const close = element('button', '', 'list-close');
  close.type = 'button';
  close.setAttribute('aria-label', menu.id === 'threads-menu' ? 'Close threads' : 'Close pinned messages');
  close.append(svgUse('x', 's'));
  close.onclick = () => menu.hidePopover();
  const undo = menu.querySelector('.pin-undo');
  const prior = document.activeElement;
  menu.replaceChildren(head, close, ...(rows.length ? [list] : []), ...(foot ? [foot] : []), ...(undo ? [undo] : []));
  if (undo?.contains(prior)) prior.focus({ preventScroll: true });
  if (prior?.classList.contains('list-close')) close.focus({ preventScroll: true });
  menu.dataset.drawn = sig;
  placeListMenu(menu);
  if (!key) return;
  const all = [...menu.querySelectorAll('.list-row')];
  const row = all.find((x) => x.dataset.key === key) || all[Math.min(at, all.length - 1)];
  const buttons = row ? [...row.querySelectorAll('button')] : [];
  // The last entry gone (unpinned): the list itself keeps focus.
  menu.tabIndex = -1;
  (buttons[part] || buttons[0] || undo?.querySelector('button') || menu).focus({ preventScroll: true });
}
function drawThreadsMenu() {
  const menu = $('threads-menu');
  if (!menu.matches(':popover-open') || menu.channelId == null || threadData.channel !== menu.channelId) return;
  const c = channelById(menu.channelId);
  const list = threadList(threadData.feed, threadData.replies, stateOf(menu.channelId)).map((t) => ({ ...t, unread: !!threadEntry(menu.channelId, t.root.seq) }));
  const label = 'Threads in ' + channelLabel(c);
  menu.setAttribute('aria-label', label);
  const rows = list.map(({ root, summary, unread }) => ({
    key: 't:' + root.seq,
    build: () => {
      const row = element('div', '', 'list-row' + (unread ? ' is-unread' : ''));
      const b = element('button', '', 'list-main');
      b.type = 'button';
      const title = rootTitle(root);
      const meta = replyCount(summary.count) + ' · ' + authorName(summary.lastAuthor) + ' · ' + ago(summary.lastAt);
      const top = element('span', '', 'list-top');
      const name = element('b', '', 'list-title');
      paintTitle(name, root, title);
      top.append(name);
      if (unread) {
        const dot = element('span', '', 'thr-u');
        dot.title = 'Unread replies';
        dot.setAttribute('aria-hidden', 'true');
        top.append(dot);
      }
      const text = element('span', '', 'list-text');
      text.append(top, element('span', meta, 'list-meta'));
      b.append(svgUse('thread', 's'), text);
      b.setAttribute('aria-label', title + ', ' + meta + (unread ? ', unread replies' : ''));
      b.onclick = () => {
        const anchor = menu.anchor;
        const returnList = currentLayout() === 'phone' ? { scroll: menu.scrollTop } : null;
        menu.hidePopover();
        openThread(root.seq, anchor, { returnList });
      };
      row.append(b);
      return row;
    },
  }));
  const foot = rows.length ? null : element('p', 'No threads yet.', 'menu-foot list-empty');
  const sig = JSON.stringify([label, threadData.ctx, list.map((t) => [t.root.seq, t.root.body, t.summary, t.unread, ago(t.summary.lastAt)])]);
  fillListMenu(menu, sig, element('strong', label), rows, foot);
}
// Every pin, one response-sized page at a time (contract v3.7: follow
// `next_cursor` until it is null). Stops early once the fetch is stale.
async function listAllPins(current, id, live) {
  const pins = [];
  let cursor = null;
  for (let page = 0; page < 50; page++) {
    const r = await current.host('history', cursor ? { op: 'list_pins', channel_id: id, cursor } : { op: 'list_pins', channel_id: id });
    if (Array.isArray(r?.pins)) pins.push(...r.pins);
    cursor = r?.next_cursor ?? null;
    if (!cursor || !live()) break;
  }
  return pins;
}
// list_pins for the open Pinned list. A refetch keeps the list it has
// until the new one is in (no "Loading" flash).
function fetchPins(id) {
  const current = store;
  const prev = pinsFetch?.channel === id ? pinsFetch : null;
  const f = { channel: id, pins: prev?.pins ?? null, loading: navigator.onLine, failed: !navigator.onLine && !prev?.pins };
  pinsFetch = f;
  if (!f.loading) return;
  listAllPins(current, id, () => pinsFetch === f).then((pins) => {
    // Seqs are never reused: one removed since is gone for good.
    if (pinsFetch === f && current === store) f.pins = pins.filter((m) => !goneSeqs.has(m.seq));
  }).catch(() => {
    if (pinsFetch === f) f.failed = true;
  }).finally(() => {
    if (pinsFetch !== f) return;
    f.loading = false;
    drawPinsMenu();
  });
}
function drawPinsMenu() {
  const menu = $('pins-menu');
  if (!menu.matches(':popover-open') || menu.channelId == null || threadData.channel !== menu.channelId) return;
  const id = menu.channelId;
  if (pinsFetch?.channel !== id) fetchPins(id);
  const c = channelById(id);
  const mayPin = canPin(settings?.me, c, managesMessages(c));
  const hiddenDeletes = pendingDeleteIdsByChannel.get(id);
  const list = pinnedList(threadData.feed, pinsFetch?.pins ?? null).filter((m) => !goneSeqs.has(m.seq) && !hiddenDeletes?.has(m.message_id));
  const label = 'Pinned in ' + channelLabel(c);
  menu.setAttribute('aria-label', label);
  const head = element('strong', '', 'list-head');
  head.append(element('span', label));
  if (mayPin && (list.length || Array.isArray(pinsFetch?.pins))) head.append(element('small', list.length + ' of ' + MAX_PINS, 'menu-meta mono'));
  const rows = list.map((m) => ({
    key: 'p:' + m.message_id,
    build: () => {
      const row = element('div', '', 'list-row pin-row');
      const who = authorName(m.author_id);
      const preview = visibleText(parseMarkdown(m.body || '')).replace(/\s+/g, ' ').trim() || (m.attachments?.length ? 'Attachment' : 'Message');
      const jump = element('button', '', 'list-main');
      jump.type = 'button';
      const top = element('span', '', 'list-top');
      top.append(element('b', who, 'list-title'), timeEl(m.created_at_ms, 'list-meta mono'));
      const text = element('span', '', 'list-text');
      text.append(top, element('span', preview, 'list-body'));
      jump.append(svgUse('pin', 's'), text);
      jump.setAttribute('aria-label', 'Jump to ' + who + '’s message: ' + preview);
      jump.onclick = () => jumpToMessage(m.seq, jump);
      row.append(jump);
      if (mayPin) {
        const unpin = element('button', '', 'list-act');
        unpin.type = 'button';
        unpin.title = 'Unpin';
        unpin.setAttribute('aria-label', 'Unpin ' + who + '’s message');
        unpin.append(svgUse('x', 's'));
        unpin.onclick = () => setPinned(m, false);
        row.append(unpin);
      }
      return row;
    },
  }));
  const f = pinsFetch;
  const foot = !rows.length ? element('p', f?.loading ? 'Loading pinned messages…' : 'Nothing pinned yet.', 'menu-foot list-empty')
    : f?.failed ? element('p', 'Showing the pins this device holds.', 'menu-foot')
    : null;
  const sig = JSON.stringify([label, mayPin, threadData.ctx, f?.loading, f?.failed, list.map((m) => [m.message_id, m.seq, m.body, m.pinned])]);
  fillListMenu(menu, sig, head, rows, foot);
}
for (const [button, id] of LIST_MENUS) {
  const menu = $(id);
  // Focus goes back to the button (or More) the list opened from, unless an
  // action moved it on purpose (the thread pane, a jump).
  menu.addEventListener('beforetoggle', (e) => {
    if (e.newState !== 'closed') return;
    const lost = menu.contains(document.activeElement) || document.activeElement === document.body;
    if (lost && menu.anchor?.isConnected && !menu.anchor.closest('[inert]')) menu.anchor.focus({ preventScroll: true });
  });
  menu.addEventListener('toggle', () => {
    const open = menu.matches(':popover-open');
    if ($(button).hasAttribute('aria-haspopup')) $(button).setAttribute('aria-expanded', String(open && menu.anchor === $(button)));
    if (!open) closeListMenu(id);
  });
  menu.addEventListener('keydown', (e) => {
    const rows = [...menu.querySelectorAll('.list-row')];
    const at = rows.findIndex((r) => r.contains(document.activeElement));
    if (['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) {
      if (!rows.length) return;
      const next = e.key === 'Home' ? 0 : e.key === 'End' ? rows.length - 1 : at < 0 ? 0 : (at + (e.key === 'ArrowDown' ? 1 : -1) + rows.length) % rows.length;
      rows[next].querySelector('button')?.focus();
    } else if (['ArrowLeft', 'ArrowRight'].includes(e.key) && at >= 0) {
      const buttons = [...rows[at].querySelectorAll('button')];
      const i = buttons.indexOf(document.activeElement);
      buttons[(i + (e.key === 'ArrowRight' ? 1 : -1) + buttons.length) % buttons.length]?.focus();
    } else return;
    e.preventDefault();
  });
}
// Rows a sync removed and why (offline.mjs `gone`, the sweep's expiries;
// an eviction from the device cache is not a removal). The open thread
// learns whether its root was deleted or expired; an open Pinned list drops
// the pins at once (its count follows) and asks the host again, which also
// catches an unpin made elsewhere of a message this device does not hold.
function noteGone(c, detail) {
  const gone = detail?.gone instanceof Map ? new Map(detail.gone) : new Map();
  if (detail?.removed && detail.reason) for (const [seq, row] of detail.changed || []) if (row === null && !gone.has(seq)) gone.set(seq, { message_id: null, reason: detail.reason });
  if (threadView.channel === c && gone.has(threadView.root)) threadView.gone = gone.get(threadView.root).reason;
  if (pendingContext?.channel === c) for (const seq of gone.keys()) pendingContext.gone.add(seq);
  const context = $('context-dialog');
  if (context.open && context.channelId === c) {
    for (const row of $('context-list').children) {
      if (gone.has(Number(row.dataset.seq))) { closeMessageContext(); break; }
    }
  }
  const f = pinsFetch;
  if (f?.channel !== c || !$('pins-menu').matches(':popover-open')) return;
  if (Array.isArray(f.pins) && gone.size) {
    const ids = new Set([...gone.values()].map((g) => g.message_id).filter((x) => x != null));
    f.pins = f.pins.filter((m) => !gone.has(m.seq) && !ids.has(m.message_id));
  }
  goneSeqs = new Set([...goneSeqs, ...gone.keys()]);
  drawPinsMenu();
  if (detail?.page || detail?.expiry) return;
  clearTimeout(pinsRefresh);
  pinsRefresh = setTimeout(() => { if (pinsFetch?.channel === c && $('pins-menu').matches(':popover-open')) fetchPins(c); }, 250);
}
let pinsRefresh = 0;
// Seqs removed while the Pinned list is open: a list_pins reply asked for
// before the removal must not bring them back.
let goneSeqs = new Set();

// Pin or unpin (pin_message). The host posts "pinned a message" in the
// channel; the sync that follows draws it, and the list follows.
async function setPinned(msg, pinned, selected = channel) {
  const current = store;
  if (!current || !selected || sessionLocked) return;
  try {
    await current.host('history', { op: 'pin_message', channel_id: selected.channel_id, message_id: msg.message_id, pinned });
    if (current !== store) return;
    status(pinned ? 'Message pinned.' : 'Message unpinned.');
    if (!pinned && !sessionLocked) {
      const restore = () => {
        if (current === store && !sessionLocked) setPinned(msg, true, selected);
      };
      const menu = $('pins-menu');
      if (menu.matches(':popover-open') && menu.channelId === selected.channel_id) {
        menu.querySelector('.pin-undo')?.remove();
        const notice = element('div', 'Message unpinned.', 'pin-undo');
        notice.setAttribute('role', 'status');
        const undo = element('button', 'Undo');
        undo.type = 'button';
        undo.onclick = () => {
          notice.remove();
          (menu.querySelector('.list-main') || menu).focus({ preventScroll: true });
          restore();
        };
        notice.append(undo);
        menu.append(notice);
        placeListMenu(menu);
        setTimeout(() => { if (!notice.contains(document.activeElement)) notice.remove(); }, 12000);
      } else {
        toast('unpin', 'Message unpinned.', '', 'Undo', restore).setAttribute('role', 'status');
      }
    }
    if (pinsFetch?.channel === selected.channel_id) fetchPins(selected.channel_id);
    await current.syncOne(selected.channel_id);
  } catch (err) {
    if (err?.message === 'conflict:pin_limit') status('This channel has ' + MAX_PINS + ' pinned messages. Unpin one first.');
    else if (err?.message === 'forbidden') status('Only moderators can pin messages here.');
    // The pin row counts toward the server's storage (contract v3.7).
    else if (err?.message === 'insufficient_space') status('Couldn’t pin: the server is out of space.');
    else handleError(err, current);
  }
}

// `reuse`: only the feed's window moved (a scroll near its end, a jump):
// the last read is drawn again when nothing was read since (no change is in
// flight), so no history is read for it (rc.3 PERF-01).
let lastFeedRead = null, feedReads = 0;
async function renderFeed({ reuse = false } = {}) {
  const version = ++renderVersion,
    current = store,
    selected = channel;
  if (!current || !channelSupportsChat(selected)) {
    $('feed').replaceChildren();
    $('message').disabled = true;
    syncSend();
    closeThread({ focus: false });
    return;
  }
  if (!feedSyncedStores.has(current)) {
    feedSyncedStores.add(current);
    current.addEventListener('synced', (e) => {
      if (store !== current) return;
      const { channel: c, changed } = e.detail;
      // An initial catch-up sync with no new rows means the cached rows on
      // screen are current, so the next live arrival can announce.
      if (!changed?.size && feedView.channel === c && !sessionLocked && !feedView.locked) {
        feedView.hydrated = true;
      }
    });
  }
  // Taken before the read: rows drawn from it may index their GIFs. A
  // channel with an event not synced yet (one opened after activity off
  // screen) syncs once; its rows wait in heldGifs until then.
  const gifs = gifGate(current, selected.channel_id);
  if (!gifs.ok && navigator.onLine && gifAsked.get(selected.channel_id) !== (gifWant.get(selected.channel_id) ?? 0)) syncForGifs(current, selected.channel_id);
  const again = reuse && !feedReads && lastFeedRead?.store === current && lastFeedRead.channel === selected.channel_id ? lastFeedRead : null;
  let history, outbox;
  if (again) ({ history, outbox } = again);
  else {
    feedReads++;
    try {
      [history, outbox] = await Promise.all([
        current.history(selected.channel_id),
        current.outbox(),
      ]);
    } finally { feedReads--; }
    lastFeedRead = { store: current, channel: selected.channel_id, history, outbox };
  }
  if (version !== renderVersion || current !== store) return;
  // This member was removed and the purge is committing: nothing is drawn
  // (the sign-in screen follows), and no lock state either.
  if (history.removed) {
    teardownSession();
    $('feed').replaceChildren();
    return;
  }
  // The session is locked (here or in another tab): tear down once, and
  // draw every row again. It ends only with a fresh sign-in (loginScreen,
  // then a new store).
  if (history.sessionLocked) {
    enterLock();
    if (!history.lockPending) { $('session-banner').hidden = false; offerPrimary(); }
  }
  const pendingDeletes = sessionLocked ? [] : outbox.filter((o) => o.kind === 'delete');
  const sendOutbox = sessionLocked ? [] : outbox.filter((o) => o.kind !== 'delete');
  syncDeleteUndoToast(pendingDeletes);
  const hidingDeletes = pendingDeletes.filter((o) => o.c === selected.channel_id);
  const hiddenDeleteIds = new Set(hidingDeletes.map((o) => o.message_id));
  const hiddenDeleteSeqs = new Set(hidingDeletes.map((o) => o.seq).filter((s) => s != null));
  const isHiddenDelete = (m) => hiddenDeleteIds.has(m.message_id) || (m.thread_root_seq != null && hiddenDeleteSeqs.has(m.thread_root_seq));
  // A preview of a queued item that is no longer queued closes.
  closeGoneOutboxPreview(sendOutbox);
  // A channel the host revoked, its purge not committed yet: locked.
  if (revokedChannels.has(selected.channel_id)) Object.assign(history, { locked: true, messages: [] });
  // A search's window of the host's messages around a result
  // (contextWindow): every row of the host's reply is drawn, merged with the
  // kept rows by seq, whatever this device keeps: above the kept rows (what
  // is older than all of them), into a gap between kept rows (a cache an
  // older client trimmed by date), and after them (newer than the last
  // sync this device committed: its syncs failing meanwhile). A seq kept
  // here is drawn once, from the kept row (the same message, following the
  // same signals). The NEW divider, the unread counts and feedView come
  // from the kept rows alone. The cache takes rows from its syncs only (a
  // row written past the sync cursor would miss a delete the cursor brings).
  const kept = history.locked ? [] : history.messages.filter((m) => !isHiddenDelete(m));
  // Work package 6: a window's thread replies (a result in a thread) are
  // never drawn in the feed; the thread pane reads them (threadData).
  const windowSplit = splitThreads(!history.locked && !sessionLocked && !lapsedChannels.has(selected.channel_id) ? contextWindow.rowsFor(selected.channel_id).filter((m) => !quietRow(m) && !isHiddenDelete(m)) : []);
  const windowRows = windowSplit.feed;
  const keptSeqs = new Set(kept.map((m) => m.seq));
  const older = windowRows.filter((m) => !kept.length || m.seq < kept[0].seq);
  const gaps = kept.length ? windowRows.filter((m) => m.seq > kept[0].seq && !keptSeqs.has(m.seq)) : [];
  const shownWindow = [...older, ...gaps];
  // Before any row is patched: surfaces showing a message that changed or
  // went recompute or close in this same task (window rows too).
  // (A window move draws the same read again: noted already.)
  if (!again) noteContent(selected.channel_id, history.locked ? null : [...shownWindow, ...[...windowSplit.replies.values()].flat().filter((m) => !keptSeqs.has(m.seq)), ...kept]);
  if (history.attachmentPolicy) attachmentPolicy.set(selected.channel_id, history.attachmentPolicy);
  syncUnsent(sendOutbox);
  const feed = $('feed');
  const atEnd = feedPinned || nearBottom(feed);
  // Work package 6: replies in threads stay out of the feed (their roots
  // carry a thread row; the thread pane shows them).
  const split = splitThreads(kept);
  const messages = split.feed;
  const me = settings.me.member_id;
  // Activity rows (arrivals, legacy voice join/leave, and go-live/stream-end
  // even when shown) and hidden rows are read with the rest; they never carry
  // the NEW divider or count as new.
  const unreadAfter = (m, seq) => m.seq > seq && isUnreadRow(m, me) && !quietRow(m);
  const latest = messages.length ? messages[messages.length - 1].seq : 0;
  const fresh = feedView.channel !== selected.channel_id;
  // Require a completed server sync for this channel on the current store so
  // returning readers' post-sign-in catch-up stays quiet.
  const ready = !history.locked && !history.unsynced && !sessionLocked && !!current.syncedAt?.has(selected.channel_id);
  const wasHydrated = !fresh && feedView.hydrated && feed.childElementCount > 0;
  const reading = feedReadable();
  let arrivedCount = 0;
  if (fresh) {
    // The NEW divider goes after the host's marker (members start with
    // what was posted before they joined read); without its state yet, it
    // goes in when the state arrives (applyReadStates).
    const marker = readMarker(selected.channel_id);
    Object.assign(feedView, { channel: selected.channel_id, newAfter: marker, latest, pending: 0, awaitRead: marker == null, hydrated: ready, locked: !!history.locked });
    fetchTrimmedThreads(selected.channel_id);
  } else {
    if (latest > feedView.latest) {
      const arrived = messages.filter((m) => unreadAfter(m, feedView.latest));
      // A delivered message ends its author's typing line.
      const typing = typingByChannel.get(selected.channel_id);
      if (typing && arrived.filter((m) => typing.delete(m.author_id)).length) renderTypingBar();
      if (arrived.length && (!atEnd || !reading)) {
        if (!atEnd) feedView.pending += arrived.length;
        if (feedView.newAfter == null) feedView.newAfter = feedView.latest;
      }
      arrivedCount = arrived.length;
      feedView.latest = latest;
    }
    feedView.hydrated = ready;
    feedView.locked = !!history.locked;
  }
  const arrivedHere = arrivedCount > 0;
  const firstNew = feedView.newAfter == null ? null : messages.find((m) => unreadAfter(m, feedView.newAfter));

  // Rows, each with a key and the signature of what it shows.
  const ctx = feedContext();
  const items = [];
  const bySeq = new Map([...shownWindow, ...messages].map((m) => [m.seq, m]));
  // The messages drawn, by content id, for the rows' actions (the open
  // thread's replies too: its pane draws them from this read).
  const windowReplies = [...windowSplit.replies.values()].flat().filter((m) => !keptSeqs.has(m.seq));
  drawnMessages = new Map([...shownWindow, ...windowReplies, ...kept].filter((m) => m.message_id != null).map((m) => [contentId(selected.channel_id, m), m]));
  closeOrphanSurfaces();
  let prev = null, lastDay = '';
  // A day divider at every change of date in seq order, keyed by the row it
  // goes before (`key`): a date seen again (a clock rollback across
  // midnight) gets its own.
  const place = (m, key) => {
    let breakBefore = false;
    const day = dayStamp(m.created_at_ms);
    if (day !== lastDay) {
      lastDay = day;
      const at = m.created_at_ms;
      items.push({ key: 'day:' + key, sig: dayText(at), build: () => dayDivider(at) });
      breakBefore = true;
    }
    if (m === firstNew) { items.push({ key: 'new', sig: '', build: newDivider }); breakBefore = true; }
    return breakBefore;
  };
  const target = (m) => {
    const t = m.reply_to_seq == null ? null : bySeq.get(m.reply_to_seq);
    return t ? [t.author_id, t.body, t.attachments?.length || 0] : null;
  };
  // One item per history row, kept or from the window: the same signature
  // (what it shows) and content (what an open editor's row is rebuilt for:
  // its body, files, the quote it replies to), so a held row follows both.
  // Signatures are worked out only for the rows the feed window draws
  // (getters: a 10k channel's other rows cost nothing). `seq`, `at` and
  // `other` (a row the unread bar counts) describe every row (FeedWindow).
  const historyItem = (m, cont, window) => {
    const key = (window ? 'w:' : '') + rowKey(m);
    const mark = (row) => { if (window) row.dataset.window = ''; return row; };
    const own = (m.kind && m.kind !== 'pin' && Number.isSafeInteger(m.event?.member_id) ? m.event.member_id : m.author_id) === me;
    const about = { seq: m.seq, at: m.created_at_ms, window, other: !own && !isActivityRow(m) };
    if (m.kind) return { key, ...about, get sig() { return JSON.stringify([ctx, window, m.seq, m.kind, m.body, m.event, m.created_at_ms, m.kind === 'join' ? serverName() : null]); }, get content() { return contentSig(m); }, build: () => mark(eventRow(m)) };
    // A kept root's thread row (work package 6); a window row has none.
    let info;
    const thread = () => (info ??= { v: window ? null : threadInfo(selected.channel_id, m, split.replies) }).v;
    return {
      key,
      ...about,
      message: m.message_id ?? null,
      // Its files' keys: the drawn rows' keep their object URLs (and bytes
      // fetched while on screen); the rest let them go.
      files: () => (m.attachments || []).map((f) => fileKey(f)),
      get sig() {
        return JSON.stringify([ctx, window, cont, m.seq, m.created_at_ms, m.body, m.edited_at_ms, m.reactions,
          (m.attachments || []).map((f) => [f.attachment_id, f.sha256, !!f.blob]), m.reply_to_seq, target(m), roleLabelFor(m.author_id),
          threadSig(thread())]);
      },
      // With the bytes held: an evicted file rebuilds a row an editor holds.
      get content() { return JSON.stringify([contentSig(m), target(m), heldBytes(m)]); },
      // A window row has the content identity of a kept one (its channel);
      // only kept rows feed the GIF picker.
      build: () => mark(messageRow(m, window ? { cont, bySeq, channel: selected.channel_id } : { cont, bySeq, gifs, thread: thread() })),
    };
  };
  const itemKey = (m, window) => (window ? 'w:' : '') + rowKey(m);
  for (const m of older) {
    const breakBefore = place(m, itemKey(m, true));
    items.push(historyItem(m, !m.kind && continuesGroup(prev, m, { breakBefore }), true));
    prev = m;
  }
  if (older.length) {
    items.push({ key: 'window-end', sig: JSON.stringify([ctx, 'window-end']), build: contextWindowBar });
    prev = null;
  }
  // Kept rows, with the window's rows in seq order: in any gap between
  // them, and after the last.
  const gapRows = [...gaps];
  const fromWindow = (g) => {
    items.push(historyItem(g, !g.kind && continuesGroup(prev, g, { breakBefore: place(g, itemKey(g, true)) }), true));
    prev = g;
  };
  // Consecutive first arrivals fold into the first one's row; the
  // reader's own arrival keeps its row ("Nova joined · invited by Mara",
  // the first-arrival screen), so it neither folds nor starts a run.
  let joins = null;
  const ownJoin = (m) => (Number.isSafeInteger(m.event?.member_id) ? m.event.member_id : m.author_id) === me;
  for (const m of messages) {
    while (gapRows.length && gapRows[0].seq < m.seq) fromWindow(gapRows.shift());
    if (quietRow(m)) continue;
    const breakBefore = place(m, itemKey(m, false));
    if (m.kind === 'join' && !ownJoin(m) && !breakBefore && joins && prev === joins.run.at(-1)) {
      const run = [...joins.run, m];
      joins.run = run;
      // `sig` is a getter (rc.3 PERF-01, worked out only for drawn rows):
      // redefined for the run, still lazy.
      Object.defineProperty(joins.item, 'sig', { configurable: true, enumerable: true, get: () => JSON.stringify([ctx, 'joins', run.map((j) => [j.seq, j.event, j.author_id, j.created_at_ms]), serverName()]) });
      joins.item.build = () => joinRunRow(run);
      prev = m;
      continue;
    }
    const item = historyItem(m, !m.kind && continuesGroup(prev, m, { breakBefore }), false);
    items.push(item);
    joins = m.kind === 'join' && !ownJoin(m) ? { item, run: [m] } : null;
    prev = m;
  }
  while (gapRows.length) fromWindow(gapRows.shift());
  if (!history.locked && !sessionLocked) {
    for (const item of sendOutbox.filter((o) => o.c === selected.channel_id && o.thread_root_seq == null).sort((a, b) => a.created - b.created)) {
      const pseudo = { author_id: me, created_at_ms: item.created, body: item.body, reply_to_seq: item.reply_to_seq };
      const cont = continuesGroup(prev, pseudo, { breakBefore: place(pseudo, 'o:' + item.id) });
      items.push({
        key: 'o:' + item.id,
        files: () => (item.files || []).map((f) => fileKey(f, item)),
        sig: JSON.stringify([ctx, cont, item.state, item.reason, item.body, (item.files || []).map((f) => f.id), item.reply_to_seq, target(pseudo), navigator.onLine]),
        content: JSON.stringify([item.body, target(pseudo)]),
        build: () => messageRow(pseudo, { cont, item, bySeq }),
      });
      prev = pseudo;
    }
  }
  if (!items.length) {
    const locked = history.locked, sessionLocked = history.sessionLocked;
    // A public channel this device has not synced yet is loading, not
    // locked.
    const loading = locked && history.unsynced && !selected.private && !sessionLocked && !history.removed && !revokedChannels.has(selected.channel_id) && !lapsedChannels.has(selected.channel_id);
    const offline = !!history.offlineLocked;
    items.push({ key: 'empty', sig: JSON.stringify([ctx, selected.channel_id, locked, loading, sessionLocked, offline, navigator.onLine]), build: () => loading ? loadingFeed() : emptyFeed(locked, sessionLocked, offline) });
  }

  // The first row in view keeps its place unless the reader is at the end;
  // a row held in place (a search result shown, a place Esc put back:
  // feedHold) keeps its own, at the end too, whatever is drawn above or
  // below it (a NEW divider placed once the read state arrives, an edit,
  // arrivals).
  const feedTop = feed.getBoundingClientRect().top;
  const held = !fresh && feedHold?.channel === selected.channel_id;
  const anchor = atEnd || fresh ? null : [...feed.children].find((n) => n.getBoundingClientRect().bottom > feedTop);
  const anchorKey = anchor?.dataset.key;
  const anchorOffset = anchor ? anchor.getBoundingClientRect().top - feedTop : 0;
  // The rows drawn: the feed window's run of them (rc.3 PERF-01), keeping
  // a row with an open editor, the focused row and a held row drawn.
  const keep = [...feed.querySelectorAll('.inline-edit-form')].map((f) => f.closest('#feed > [data-key]')?.dataset.key);
  keep.push(document.activeElement?.closest?.('#feed > [data-key]')?.dataset.key, held ? heldRow()?.dataset.key : null);
  // A jump aims the run (feedWin.aim): drawn away from the present, the
  // feed is no longer stuck to its end, or it would go straight back.
  const aimed = feedWin.target != null;
  const drawn = feedWin.pick(items, { channel: selected.channel_id, fresh, atEnd, newKey: firstNew ? 'new' : null, keep: keep.filter(Boolean) });
  const away = aimed && !feedWin.atTail();
  if (away) { feedPinned = false; feedStuck = null; }
  // A jump or a channel opened anew: the run's growing starts over.
  if (aimed || fresh) feedGrew = null;
  // An editor on a row the run leaves out (it no longer stretches the run
  // past its size) sets its changed text aside; the row drawn again opens
  // it again (reopenEdits).
  const drawnIds = new Set(drawn.map((i) => i.message).filter((id) => id != null));
  for (const editor of [...openEditors]) {
    const row = editor.form?.closest('#feed > [data-key]');
    if (row && !feedWin.drawn(row.dataset.key) && !(row.feedMessage != null && drawnIds.has(row.feedMessage))) editor.park();
  }
  const liveArrival = wasHydrated && ready && !reuse && !aimed && feedWin.atTail() && arrivedCount > 0 && arrivedCount <= MAX_LIVE_ANNOUNCE;
  patchFeed(feed, drawn, { quiet: !liveArrival });
  if (!history.locked) reopenEdits(selected.channel_id, kept, shownWindow);
  pruneGifs(selected.channel_id, history.locked ? new Set() : new Set(items.map((i) => i.key)));
  syncScrollbar(feed);
  const files = new Set();
  for (const item of drawn) for (const key of item.files?.() ?? []) files.add(key);
  // A thread root's picture titles its thread in the Threads list and the
  // pane (paintTitle), drawn in the feed or not.
  if (!history.locked) for (const m of messages) if (m.attachments?.length && (m.thread || split.replies.has(m.seq))) for (const f of m.attachments) files.add(fileKey(f));
  // The open thread's files keep their object URLs too (its root's as
  // well: the pane shows it, drawn in the feed or not).
  if (threadView.channel === selected.channel_id && threadView.root != null && !history.locked)
    for (const r of [bySeq.get(threadView.root), ...(split.replies.get(threadView.root) || [])]) for (const f of r?.attachments || []) files.add(fileKey(f));
  historyFiles.retain(files);
  feed.classList.toggle('is-empty', items.length === 1 && items[0].key === 'empty');
  const lastPost = [...feed.querySelectorAll('.post')].pop();
  if (lastPost && !feed.querySelector('.post[tabindex="0"]')) lastPost.tabIndex = 0;
  syncEventRows();
  paintQuietRecent();
  const divider = feed.querySelector('.newline');
  // The divider's place in the feed's scrolled content (the feed is not its offsetParent).
  const dividerAt = divider && divider.getBoundingClientRect().top - feed.getBoundingClientRect().top + feed.scrollTop;
  if (fresh && divider && dividerAt < feed.scrollHeight - feed.clientHeight) {
    // Open at the first unread message when it is more than a screen up.
    feedStuck = null;
    feed.scrollTop = Math.max(0, dividerAt - cssPx('--sp-10', 24));
    feedPinned = nearBottom(feed);
  } else if (held && keepHeld()) {
    // Kept where it was.
  } else if (atEnd && !away) stickFeed();
  else if (anchorKey) {
    const kept = [...feed.children].find((n) => n.dataset.key === anchorKey);
    if (kept) { feedStuck = null; feed.scrollTop += kept.getBoundingClientRect().top - feedTop - anchorOffset; }
  }
  if (nearBottom(feed)) { feedView.pending = 0; markRead(false, fresh ? 'open' : arrivedHere ? 'arrival' : 'render'); }
  syncFeedBars();
  // No send_messages here (rc.4): the composer stays, disabled, and says so.
  const blocked = sendBlocked(selected);
  $('message').disabled = history.locked || history.sessionLocked || sessionLocked || !!blocked;
  $('compose-form').dataset.blocked = blocked ? 'true' : '';
  $('attach').disabled = $('message').disabled;
  if (blocked) $('message').placeholder = blocked;
  syncSend();
  // The thread pane and the Threads and Pinned lists draw from this read.
  threadData = {
    channel: selected.channel_id, feed: messages, replies: split.replies, locked: !!history.locked || sessionLocked, ctx,
    windowFeed: shownWindow, windowReplies: windowSplit.replies,
    outbox: history.locked || sessionLocked ? [] : sendOutbox.filter((o) => o.c === selected.channel_id && o.thread_root_seq != null),
  };
  drawThreadPane();
  if ($('threads-menu').matches(':popover-open')) drawThreadsMenu();
  if ($('pins-menu').matches(':popover-open')) drawPinsMenu();
}

// The typing line shows a count only for work that needs attention beyond
// the visible rows. Pending messages retry automatically.
function updateUnsentNotice() {
  const button = $('unsent-notice');
  if (!unsentItems.length) { button.hidden = true; return; }
  const visible = (item) => {
    const list = item.thread_root_seq == null ? $('feed') : $('thread-list');
    const row = list.querySelector('[data-outbox-id="' + CSS.escape(item.id) + '"]');
    if (!row?.getClientRects().length || !row.querySelector('.unsent-acts')) return false;
    const rect = row.getBoundingClientRect(), view = list.getBoundingClientRect();
    const top = list === $('feed') ? Math.max(view.top, $('unread-bar').getBoundingClientRect().bottom) : view.top;
    const bottom = list === $('feed') && !$('jump-present').hidden
      ? Math.min(view.bottom, $('jump-present').getBoundingClientRect().top) : view.bottom;
    return rect.top >= top && rect.bottom <= bottom;
  };
  button.hidden = document.activeElement !== button && !$('unsent-dialog').open && unsentItems.every(visible);
}
$('unsent-notice').addEventListener('blur', () => queueMicrotask(updateUnsentNotice));
$('thread-list').addEventListener('scroll', () => { if (unsentItems.length) updateUnsentNotice(); }, { passive: true });
const outboxLayout = new ResizeObserver(() => { if (unsentItems.length) updateUnsentNotice(); });
outboxLayout.observe($('thread-list'));
outboxLayout.observe($('feed'));
let outboxVersion = 0;
function syncUnsent(outbox = null) {
  const current = store;
  const version = ++outboxVersion;
  const apply = (items) => {
    if (version !== outboxVersion || current !== store) return;
    if (sessionLocked || current?.lockedNow) items = [];
    items = items.filter((o) => o.kind !== 'delete');
    closeGoneOutboxPreview(items);
    const check = $('unsent-confirm');
    if (check.open && !items.some((item) => item.id === check.snapshot.id &&
        item.state === check.snapshot.state && item.reason === check.snapshot.reason)) check.close();
    unsentItems = items.filter((o) => o.state !== 'pending').sort((a, b) => a.created - b.created);
    const n = unsentItems.length;
    const returnToDraft = !n && ($('unsent-dialog').open || document.activeElement === $('unsent-notice'));
    $('unsent-open').hidden = !n;
    $('unsent-count').textContent = n ? String(n) : '';
    $('typing-bar').toggleAttribute('data-unsent', n > 0);
    $('unsent-notice-text').textContent = n + ' unsent';
    if ($('unsent-dialog').open) {
      if (n) drawUnsent();
      else $('unsent-dialog').close();
    }
    if (returnToDraft && !sessionLocked) $('message').focus({ preventScroll: true });
    updateUnsentNotice();
  };
  if (outbox) apply(outbox);
  else current?.outbox().then(apply).catch(() => {});
}
function outboxWhere(item) {
  const where = channelById(item.c);
  const channel = where ? (where.isDm || where.peer_id != null ? '@' : '#') + where.name : 'Unavailable channel';
  return channel + (item.thread_root_seq != null ? ' · thread #' + item.thread_root_seq
    : item.reply_to_seq != null ? ' · reply to #' + item.reply_to_seq : '');
}
// A recovery copy is local. Never label a download as completed: the
// browser or OS can still cancel it after the handoff.
function recoveryFiles(item, current) {
  const box = element('div', '', 'unsent-files');
  const limit = attachmentPolicy.get(item.c)?.bytes;
  for (const [i, file] of item.files.entries()) {
    const line = element('div', '', 'unsent-file');
    const name = element('span', '', 'unsent-filename');
    name.title = file.name;
    const dot = file.name.lastIndexOf('.');
    const cut = dot > 0 && file.name.length - dot < 14 ? dot : file.name.length;
    name.append(element('span', file.name.slice(0, cut)), document.createTextNode(file.name.slice(cut)));
    const size = element('small', fileSize(file.blob.size));
    if (limit > 0 && file.blob.size > limit) size.append(' · Over ' + fileSize(limit) + ' limit');
    const save = element('button', 'Save', 'btn');
    save.type = 'button';
    save.setAttribute('aria-label', 'Save ' + file.name);
    save.onclick = async () => {
      if (store !== current || sessionLocked || current.lockedNow || save.disabled) return;
      save.disabled = true;
      try {
        const original = (await current.outbox()).find((o) => o.id === item.id);
        const copy = original?.files.find((f) => f.id === file.id);
        if (!save.isConnected || current !== store || sessionLocked || current.lockedNow) return;
        if (!copy) { syncUnsent(); return; }
        const link = document.createElement('a');
        link.download = copy.name;
        link.href = URL.createObjectURL(copy.blob.slice(0, copy.blob.size, 'application/octet-stream'));
        link.click();
        setTimeout(() => URL.revokeObjectURL(link.href), 60000);
      } catch {
        if (save.isConnected) size.textContent = 'Couldn’t save. Try again.';
      } finally {
        save.disabled = false;
        if (document.activeElement === document.body || document.activeElement === save.closest('dialog')) save.focus({ preventScroll: true });
      }
    };
    line.hidden = i >= 3 && !expandedFiles.has(item.id);
    line.append(name, size, save);
    box.append(line);
  }
  if (item.files.length > 3) {
    const more = element('button', '', 'btn ghost');
    more.type = 'button';
    const paint = () => {
      const open = expandedFiles.has(item.id);
      more.setAttribute('aria-expanded', String(open));
      more.textContent = open ? 'Show first 3 files' : 'Show ' + (item.files.length - 3) + ' more';
      [...box.querySelectorAll('.unsent-file')].slice(3).forEach((line) => { line.hidden = !open; });
    };
    more.onclick = () => { if (!expandedFiles.delete(item.id)) expandedFiles.add(item.id); paint(); };
    paint();
    box.append(more);
  }
  return box;
}

function confirmRecovery(item, current, action, opener) {
  const dialog = $('unsent-confirm'), confirm = $('unsent-apply');
  if (dialog.open || sessionLocked || store !== current || current.lockedNow || recovering.has(item.id)) return;
  const discard = action === 'discard', count = item.files?.length ?? 0;
  confirm.textContent = discard ? 'Discard' : 'Send text only';
  confirm.classList.toggle('is-danger', discard);
  confirm.classList.toggle('btn-accent', !discard);
  $('unsent-question').textContent = discard ? 'Discard this message?' : 'Send text only?';
  $('unsent-consequence').textContent = discard
    ? 'This removes the message' + (count ? ' and its files' : '') + ' from this device. You can’t undo this.'
    : 'This removes the attachments from the message and sends only the text. Save any files you need first.';
  const summary = $('unsent-summary');
  summary.replaceChildren(element('strong', outboxWhere(item) + ' · ' + count + (count === 1 ? ' file' : ' files')),
    element('p', visibleText(parseMarkdown(item.body || '')), 'unsent-body'));
  if (count) summary.append(recoveryFiles(item, current));
  dialog.snapshot = item;
  confirm.onclick = () => {
    if (!dialog.open || confirm.disabled || dialog.snapshot !== item) return;
    dialog.close();
    recoverMessage(item, current, action);
  };
  confirm.disabled = !discard && !navigator.onLine;
  surfaceOpened(dialog, opener);
  dialog.showModal();
  $('unsent-cancel').focus({ preventScroll: true });
}
$('unsent-confirm').addEventListener('beforetoggle', (e) => {
  if (e.newState !== 'closed') return;
  $('unsent-summary').replaceChildren();
  $('unsent-apply').onclick = null;
  $('unsent-confirm').snapshot = null;
});
$('unsent-confirm').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && e.repeat) e.preventDefault();
});
$('unsent-cancel').onclick = () => $('unsent-confirm').close();
function drawUnsent() {
  const current = store;
  const list = $('unsent-list');
  // An unchanged outbox must not interrupt a file save or steal focus.
  const signature = JSON.stringify(unsentItems.map((o) =>
    [o.id, o.state, o.reason, outboxWhere(o), canRecover(o), attachmentPolicy.get(o.c)?.bytes, navigator.onLine]));
  if (list.signature === signature) return;
  list.signature = signature;
  const before = [...list.children], top = list.scrollTop;
  const focused = document.activeElement.closest('.unsent-item');
  const at = focused ? before.indexOf(focused) : before.findIndex((row) => recovering.has(row.dataset.outboxId));
  list.replaceChildren(...unsentItems.map((item) => {
    const row = element('li', '', 'unsent-item');
    row.dataset.outboxId = item.id;
    row.tabIndex = -1;
    const head = element('div', '', 'unsent-head');
    head.append(element('b', outboxWhere(item)), timeEl(item.created, 'mono'));
    const why = item.state === 'review' ? 'Not sent after you signed in again'
      : item.state === 'failed_access' ? 'You lost access'
      : 'Delivery failed: ' + failureText(item);
    const blocks = parseMarkdown(item.body || '');
    const text = element('p', '', 'unsent-body');
    row.append(head, text);
    if (hasSpoiler(blocks)) {
      const toggle = element('button', '', 'sst-act btn unsent-show');
      toggle.type = 'button';
      toggle.setAttribute('aria-label', 'Show spoilers');
      const draw = () => {
        const shown = unsentShown.has(item.id);
        text.textContent = shown ? item.body : visibleText(blocks);
        toggle.textContent = shown ? 'Hide' : 'Show';
        toggle.setAttribute('aria-pressed', String(shown));
      };
      toggle.onclick = () => {
        if (!unsentShown.delete(item.id)) unsentShown.add(item.id);
        draw();
      };
      draw();
      row.append(toggle);
    } else text.textContent = item.body || '';
    if (item.files?.length) row.append(recoveryFiles(item, current));
    row.append(element('small', why, 'unsent-why'), outboxActions(item, current, true));
    return row;
  }));
  list.scrollTop = top;
  if (at >= 0 && !$('unsent-confirm').open) {
    const next = [...list.children].find((r) => r.dataset.outboxId === focused?.dataset.outboxId) ||
      list.children[Math.min(at, list.children.length - 1)];
    next?.focus({ preventScroll: true });
    next?.scrollIntoView({ block: 'nearest' });
  }
}
function openUnsent() {
  if (sessionLocked || !unsentItems.length || !store || store.lockedNow || $('unsent-dialog').open) return;
  try { if ($('server-menu').matches(':popover-open')) $('server-menu').hidePopover(); } catch {}
  drawUnsent();
  $('unsent-dialog').showModal();
}
$('unsent-open').onclick = openUnsent;
$('unsent-notice').onclick = openUnsent;
$('unsent-close').onclick = () => $('unsent-dialog').close();
// Items whose spoilers are shown, while the dialog is open. Closing it
// forgets them and empties the list.
const unsentShown = new Set();
$('unsent-dialog').addEventListener('close', () => {
  if ($('unsent-dialog').open) return;
  unsentShown.clear();
  expandedFiles.clear();
  $('unsent-list').signature = null;
  $('unsent-list').replaceChildren();
  updateUnsentNotice();
});

function keepChannelDraft() {
  if (channelSupportsChat(channel)) {
    // A draft the Commands chip set aside outlives an unused "/" (not one
    // whose command is still running: that command restores it when done).
    const id = channel.channel_id, value = $('message').value;
    if (slashSaved.has(id) && /^\/[a-z]*$/i.test(value) && !slashSubmitted.has(id) && runningCommand?.origin !== id) {
      drafts.set(id, slashSaved.get(id));
      slashSaved.delete(id);
    } else drafts.set(id, value);
  }
}
function selectChannel(next) {
  if (clipJob && clipJob.id !== next?.channel_id) cancelCompression();
  keepChannelDraft();
  // The thread pane belongs to its channel (work package 6): it closes,
  // keeping its draft.
  if (threadView.channel != null && threadView.channel !== next?.channel_id) closeThread({ focus: false });
  if ($('context-dialog').channelId != null && $('context-dialog').channelId !== next?.channel_id) closeMessageContext();
  for (const id of ['threads-menu', 'pins-menu']) closeListMenu(id);
  channel = next;
  crossDm.show(next);
  if (next) palette?.visit(next.channel_id);
  // Remembered for the next start's sync order; synced now if the
  // background has not reached it yet (rc.3 PERF-04).
  if (next && channelSupportsChat(next)) store?.visit(next.channel_id);
  if (!contextWindow.open(next?.channel_id)) dismissContextWindow();
  for (const editor of [...openEditors]) editor.park();
  readHeld = false;
  setReply(null);
  closeMessageMenu();
  if ($('emoji-popover')?.target) $('emoji-popover').hidePopover();
  closeSlash();
  closeMention();
  historyFiles.clear();
  drawDraftFiles();
  $('attach').disabled = true;
  const voice = next?.kind === 'voice';
  $('channel-name').textContent = next?.name ?? 'No channels';
  $('channel-symbol').setAttribute('href', voice ? '#i-vol' : next?.isDm ? '#i-at' : next?.private ? '#i-lock' : '#i-hash');
  feedPinned = true;
  syncVoiceChatLayout();
  media.selectRoom(voice ? next.channel_id : null);
  $('message').value = drafts.get(next?.channel_id) || '';
  composerPlaceholder();
  // The sidebar follows: a DM shows the inbox, a channel the channel list.
  if (next && !next.isDm) lastServerChannel = next.channel_id;
  if (next?.kind === 'voice') lastVoiceRoom = next.channel_id;
  if (next?.isDm && !inboxOpen) openInbox();
  else if (next && !next.isDm && inboxOpen) closeInbox();
  for (const button of sidebarRows()) {
    const id = Number(button.dataset.id);
    if (id === next?.channel_id) button.setAttribute('aria-current', 'page');
    else button.removeAttribute('aria-current');
  }
  paintUnread();
  publishUnread();
  renderTypingBar();
  syncWorkspaceChrome();
  $('feed').replaceChildren();
  const current = store;
  renderFeed().catch((e) => handleError(e, current));
}
// Room preview ordering (Host contract v3, C1): each room's presence carries
// a monotonic preview_rev, and a reply is applied only when its rev is above
// the last one applied for that room. An earlier reply that arrives after a
// newer one is dropped. A host without revs is applied as it comes.
let presenceRevs = { store: null, revs: new Map() };
function newerPresence(current, room, presence) {
  if (presenceRevs.store !== current) presenceRevs = { store: current, revs: new Map() };
  const rev = presence?.voice_preview?.preview_rev;
  if (!Number.isSafeInteger(rev)) return true;
  const last = presenceRevs.revs.get(room);
  if (last != null && rev <= last) return false;
  presenceRevs.revs.set(room, rev);
  return true;
}
// One room's presence, for a preview invalidation. A refusal is the host
// withdrawing access: the full refresh purges.
async function refreshRoomPreview(current, room) {
  const epoch = offlineEpoch;
  try {
    const fence = leaveFence();
    const reply = await current.host('presence', { channel: room });
    const presence = sinceLeave(fence || leaveFence(), room, reply);
    if (store !== current || !navigator.onLine || media?.networkOffline || offlineEpoch !== epoch || !media?.rooms.has(room)) return;
    if (!newerPresence(current, room, presence)) return;
    lastPresence.set(room, presence);
    // Who is here, their streams and their mute show in the sidebar: a
    // change there takes the full refresh; speaking and stills do not.
    const shape = (r) => JSON.stringify([r?.occupants, (r?.tracks || []).map(t => [t.member_id, t.track, t.generation, t.kind, t.title]),
      (r?.preview?.members || []).map(m => [m.member_id, m.muted])]);
    const before = shape(media.rooms.get(room));
    media.refreshRoomData(room, presence, members);
    if (shape(media.rooms.get(room)) !== before) { requestRefresh(); return; }
    if (media.selectedRoom === room) media.drawStage();
    syncWorkspaceChrome();
  } catch (e) {
    if (store === current && navigator.onLine && !media?.networkOffline) requestRefresh();
  }
}
// What a moderator did to this member, in words (rc.4).
function moderated(ev) {
  const by = members.get(ev.actor_id) || 'A moderator';
  const room = (id, fallback = 'voice') => settings?.channels?.find((c) => c.channel_id === id)?.name || fallback;
  if (ev.action === 'server_muted') status(by + ' muted you in voice. You can’t unmute until a moderator unmutes you.');
  else if (ev.action === 'server_unmuted') status(by + ' unmuted you. You can talk again.');
  else if (ev.action === 'voice_disconnected') status(by + ' disconnected you from ' + room(ev.channel_id) + '.');
  else if (ev.action === 'voice_moved') status(by + ' moved you to ' + room(ev.target_channel_id, 'another room') + '.');
  if (settings?.me && (ev.action === 'server_muted' || ev.action === 'server_unmuted')) {
    settings.me.server_muted = ev.action === 'server_muted';
    media?.paintControls?.();
    media?.reportDesktopVoice?.();
    syncWorkspaceChrome();
  }
  // Moved or disconnected by the host: the call follows (room-media
  // tracks pending moves until the destination room loads); a move opens the new room.
  if (ev.action === 'voice_moved' && Number.isSafeInteger(ev.target_channel_id)) {
    media?.followMove?.(ev.channel_id, ev.target_channel_id, { refreshBaseline: refreshPass });
  }
  if (ev.action === 'voice_disconnected') media?.followDisconnect?.(ev.channel_id);
}
async function startEventLoop(current) {
  eventLoopCancel?.abort();
  const ctrl = new AbortController();
  eventLoopCancel = ctrl;
  try {
    await runEventLoop(current, ctrl);
  } finally {
    // A loop that ended on its own (the page was hidden) leaves no stale
    // controller behind, or pageshow and visibilitychange would not restart it.
    if (eventLoopCancel === ctrl) eventLoopCancel = null;
  }
}
async function runEventLoop(current, ctrl) {
  let seq = 0;
  // Who this loop is for, and where (rc.4): a kick's reason can arrive
  // after another request already ended the session.
  const me = { id: settings?.me?.member_id, server: serverName() };
  // The preview cursor (Host contract v3, C3) is separate from the host's
  // own and is sent only once a reply has given one.
  let previewSeq = null;
  // Read states are fetched whole once the cursor is set, and again after a
  // failed wait: what changed in between came with no event here.
  let resync = true;
  // Superseded (active on another device), the loop goes on for read states
  // only, so reading there clears the counts here.
  let hostDown = false;
  while (!ctrl.signal.aborted && store === current && !sessionLocked && !pageHidden) {
    if (!navigator.onLine) {
      await new Promise((r) => setTimeout(r, 1500));
      continue;
    }
    try {
      const gen = accessGen;
      const res = await current.host('events', { op: 'wait', since: seq, timeout_ms: 10000, ...(previewSeq != null ? { preview_since: previewSeq } : {}) });
      if (ctrl.signal.aborted || store !== current) { lateRemoval(res, me); break; }
      if (hostDown || media?.hostDown) { hostDown = false; dispatchEvent(new CustomEvent('noise:host-reachability', { detail: { reachable: true } })); }
      const events = Array.isArray(res.events) ? res.events : [];
      let checkInvites = resync;
      if (resync) {
        resync = false;
        fetchReadStates(current).catch(() => { resync = true; });
      }
      // Each chat and read event carries this member's read state of its
      // channel, as of delivery (left out for a channel the page dropped
      // since the wait was sent).
      const states = events.filter((ev) => (ev?.kind === 'chat' || ev?.kind === 'read') && ev.read).map((ev) => ev.read);
      applyReadStates(states, { notify: true, gen });
      for (const ev of events) {
        if (ev?.kind !== 'expired' || !Number.isSafeInteger(ev.channel_id) || !Array.isArray(ev.seqs) || !ev.seqs.length ||
            ev.seqs.length > 500 || !ev.seqs.every(Number.isSafeInteger) || !Array.isArray(ev.thread_roots_changed)) continue;
        await current.applyExpiry(ev);
        if (ctrl.signal.aborted || current !== store) return;
        for (const root of ev.thread_roots_changed) threadExtra.delete(ev.channel_id + ':' + root.root_seq);
      }
      if (typeof res.seq === 'number') seq = current.eventSeq = res.seq;
      previewSeq = Number.isSafeInteger(res.preview_seq) ? res.preview_seq : null;
      // `resync` (contract v3.7): the host's event ring overran this cursor,
      // so events were lost. Everything they could have said is fetched
      // again: read states here, every channel's history (tombstones
      // included) and the channel list by the full refresh below, and the
      // thread and pin states held on the side.
      const lost = events.some((ev) => ev?.kind === 'resync');
      if (lost) {
        // Every channel's history again, not only the open and recent
        // ones: the background takes the rest, and opening one syncs it.
        current.forgetSynced();
        threadExtra.clear();
        if (pinsFetch) { pinsFetch = null; drawPinsMenu(); }
      }
      if (lost || events.some(ev => ev?.kind === 'expired')) fetchReadStates(current).catch(() => { resync = true; });
      // Server health (health.mjs): the owner's page and a member's reachability prompt.
      if (events.some((ev) => ev?.kind === 'health' || ev?.kind === 'reachability')) dispatchEvent(new CustomEvent('noise:host-events', { detail: { store: current, events } }));
      let needFullRefresh = false;
      const chatChannels = new Set();
      let presenceChanged = false;
      const presenceRooms = new Set();
      const previewRooms = new Set();
      for (const ev of events) {
        if (!ev || typeof ev !== 'object') continue;
        if (ev.kind === 'chat' && typeof ev.channel_id === 'number') {
          chatChannels.add(ev.channel_id);
          crossDm.chat(ev.channel_id);
        } else if (ev.kind === 'presence' && ev.preview === true && typeof ev.channel_id === 'number' && media?.rooms.has(ev.channel_id)) {
          // A room preview change (speaking, mute, stills, viewers): that
          // room's presence only, not a workspace refresh (WP7).
          previewRooms.add(ev.channel_id);
        } else if (ev.kind === 'presence' && Number.isSafeInteger(ev.channel_id)) {
          // Who is in that room changed: its presence is read again, not every room's.
          presenceRooms.add(ev.channel_id);
        } else if (ev.kind === 'presence' || ev.kind === 'soundboard') {
          presenceChanged = true;
        } else if (ev.kind === 'channels' || ev.kind === 'members' || ev.kind === 'resync' || ev.kind === 'permissions') {
          // Roles, overrides and membership change what this member may do
          // (rc.4): my_permissions is read again with the list.
          permsStale = true;
          needFullRefresh = true;
        } else if (ev.kind === 'moderation' && ev.member_id === settings?.me?.member_id) {
          if (ev.action === 'kicked' || ev.action === 'banned') {
            // The session ends: its reason first (the removal screen), then
            // the store's removal (purge, sign-in screen).
            removalNotice = { action: ev.action, reason: typeof ev.reason === 'string' ? ev.reason : '', actorName: members.get(ev.actor_id) || '', serverName: serverName() };
            current.removed().catch(() => {});
            return;
          }
          permsStale = true;
          needFullRefresh = true;
          moderated(ev);
        } else if (ev.kind === 'voice_invite' && ev.target_id === settings?.me?.member_id) {
          checkInvites = true;
        } else if (ev.kind === 'voice_invite_declined') {
          mgmt?.inviteDeclined(ev);
        } else if (ev.kind === 'typing' && typeof ev.channel_id === 'number' && typeof ev.member_id === 'number') {
          if (ev.member_id === settings?.me?.member_id) continue;
          let map = typingByChannel.get(ev.channel_id);
          if (!map) { map = new Map(); typingByChannel.set(ev.channel_id, map); }
          const ttlMs = Number.isFinite(ev.ttl_ms) && ev.ttl_ms > 0 ? Math.min(ev.ttl_ms, TYPING_MAX_TTL_MS) : TYPING_TTL_MS;
          map.set(ev.member_id, Date.now() + ttlMs);
          renderTypingBar();
        } else if (ev.kind === 'dm_route') {
          crossDm.event(ev);
        } else if (ev.kind === 'superseded' && ev.member_id === settings?.me?.member_id) {
          refreshOnline(current, null, true);
        }
      }
      // Reconcile against pending invites, never replay a stale alert from
      // a missed event after a decline, permission change or room departure.
      if (checkInvites || lost || (mgmt?.hasPendingInvites() && (needFullRefresh || presenceChanged || presenceRooms.size))) {
        mgmt?.loadPendingVoiceInvites();
      }
      // Chat events are handled even when the same batch also asks for a
      // refresh (presence, channels), so unread marks and the DM badge never
      // miss a message; the refresh then redraws with them in place.
      if (chatChannels.size) {
        // First, before any sync or render: the GIF picker drops what these
        // channels showed (an edit may have hidden it).
        const heldFor = new Set([...chatChannels].filter((chId) => gifEvent(current, chId)));
        for (const chId of chatChannels) {
          if (chId === channel?.channel_id) syncForGifs(current, chId);
          // Off screen too: held tiles come back only after a sync.
          else if (heldFor.has(chId)) syncForGifs(current, chId);
          // And search's results there follow the host (search.synced).
          else if (search.follows(chId)) current.syncOne(chId).catch(() => {});
          // Otherwise synced when opened (rc.3 PERF-04: refreshes no longer
          // sync every channel).
          else current.markStale(chId);
        }
      }
      // A DM from a new conversation is not in dmList yet: refresh, which
      // republishes the badge once the list is current.
      const unknownDm = [...chatChannels].some((id) => !knownChannel(id));
      if (needFullRefresh || presenceChanged || unknownDm) requestRefresh();
      else {
        if (presenceRooms.size) refresh(presenceRooms);
        for (const room of previewRooms) if (!presenceRooms.has(room)) refreshRoomPreview(current, room);
      }
    } catch (err) {
      if (ctrl.signal.aborted || store !== current) break;
      if (['unauthenticated', 'member_removed', 'session revoked', 'signed out'].includes(err.message)) {
        handleError(err, current);
        break;
      }
      resync = true;
      // The host is down or restarting (no answer, a proxy's 5xx): a call
      // shows it at once and rejoins when the host is back (room-media).
      if (!hostDown && !isBusy(err) && (err?.name === 'TypeError' || err?.name === 'TimeoutError' || /^HTTP 5\d\d$/.test(err?.message))) {
        hostDown = true;
        dispatchEvent(new CustomEvent('noise:host-reachability', { detail: { reachable: false } }));
      }
      await new Promise((r) => setTimeout(r, 2000));
    }
  }
}

// What the channel sidebar renders, minus volatile fields (bandwidth
// allocation), so refresh() only rebuilds #channels when it would differ.
let channelsView = { store: null, signature: '', groups: [] };
function channelsSignature(sectionSpecs, rooms, presences, visibleRooms) {
  const people = new Set();
  const roomState = rooms.map((room) => {
    const entry = presences.get(room.channel_id);
    if (!visibleRooms.has(room.channel_id) || !entry) return [room.channel_id, 'hidden'];
    if (entry.unavailable) return [room.channel_id, 'unavailable'];
    const { tracks = [], ...rest } = entry.presence;
    for (const id of rest.voice_members ?? rest.members ?? []) people.add(id);
    for (const t of tracks) people.add(t.member_id);
    if (rest.voice_preview?.version === 1) {
      // Speech changes several times during a conversation. Paint the ring
      // in place so a speaking update never removes a focused room button.
      rest.voice_preview = {...rest.voice_preview, members:rest.voice_preview.members?.map(({speaking,...state}) => state)};
    }
    return [room.channel_id, rest, tracks.map(({ allocation, ...t }) => t)];
  });
  for (const section of sectionSpecs) for (const c of section.entries) if (c.isDm) people.add(c.peer_id);
  return JSON.stringify({
    me: settings?.me?.member_id,
    selfVoice: media?.call ? [media.call.channel, !!media.call.muted, !!media.deafened] : null,
    // Unread, mentions and mute are painted in place (paintUnread).
    sections: sectionSpecs.map((section) => [section.name, section.showEmpty, section.section_id ?? null, section.entries]),
    // Management controls (rc.4) follow manage_channels.
    manage: !!mgmt?.can('manage_channels'),
    rooms: roomState,
    people: [...people].sort((a, b) => a - b).map((id) => [id, members.get(id) ?? null, profiles.get(id) ?? null]),
  });
}

// One refresh runs at a time. A request that arrives while one runs gets one
// more pass after it, since the running pass may have read the host before
// the change that prompted the request.
// Resolves 'ok', 'busy' or 'error' (undefined when skipped).
let refreshAgain = false;
let offlineEpoch = 0;
// Whose presence the next pass reads: 'all' rooms, or the Set of rooms an
// event named (a join or leave there; the other rooms keep what they had).
// Every request that names no rooms (the timer, a DOM handler) wants all.
let pendingScope = null;
function mergeScope(a, b) {
  if (!a) return b instanceof Set ? new Set(b) : b;
  if (a === 'all' || b === 'all') return 'all';
  for (const room of b) a.add(room);
  return a;
}
function refresh(rooms = null) {
  if (!store || sessionLocked) return Promise.resolve();
  pendingScope = mergeScope(pendingScope, rooms instanceof Set ? rooms : 'all');
  if (refreshing) {
    refreshAgain = true;
    checkAccess(store);
    return refreshing;
  }
  const current = store;
  const chain = (async () => {
    let result;
    do {
      refreshAgain = false;
      const scope = pendingScope ?? 'all';
      pendingScope = null;
      result = await refreshOnce(current, scope);
    } while (refreshAgain && current === store && !sessionLocked);
    return result;
  })();
  refreshing = chain;
  chain.then(() => { if (refreshing === chain) refreshing = null; });
  return chain;
}
// A refresh asked for while one runs (that one may be waiting on the
// store's serial queue, behind a long sync) still reads the channel list at
// once: access follows the host's answer, not the end of that refresh.
let accessCheck = null;
function checkAccess(current) {
  if (accessCheck || !current || current !== store || sessionLocked) return;
  const gen = accessGen;
  accessCheck = retryBusy(() => current.listChannels())
    .then(({ reply, fresh, n }) => { if (fresh) applyAccess(current, reply, n, gen); }, () => {})
    .finally(() => { accessCheck = null; });
}
const lastPresence = new Map();
let lastPresenceStore = null;
let refreshPass = 0;
async function refreshOnce(current, scope = 'all') {
  const pass = ++refreshPass;
  // A list already in flight when a new DM was tapped cannot rule it out.
  const linkAtStart = pendingLink;
  const notices = statusStamp;
  const epoch = offlineEpoch;
  const offlineStale = () => {
    if (sessionLocked) return true;
    if (current.offlineView || offlineEpoch === epoch) return false;
    if (navigator.onLine) refreshAgain = true;
    return true;
  };
  if (lastPresenceStore !== current) { lastPresence.clear(); lastPresenceStore = current; }
  {
    try {
      // Access applies as soon as the list arrives, not after the rest, and
      // only from the newest list (store.listChannels numbers them).
      const gen = accessGen;
      // What this member may do (rc.4 my_permissions): at sign-in and
      // after a change of roles, overrides or membership.
      const readPerms = permsStale && !!mgmt && !current.offlineView;
      if (readPerms) permsStale = false;
      const [{ reply: listReply, fresh, n }, directory, roster] = await Promise.all([
        retryBusy(() => current.listChannels()).then((list) => { if (list.fresh) applyAccess(current, list.reply, list.n, gen); return list; }),
        retryBusy(() => current.host('account', { op: 'list_members' })),
        refreshOnline(current),
        readPerms ? retryBusy(() => mgmt.loadPermissions()).catch(() => { permsStale = true; }) : null,
      ]);
      // 'partial' when the roster or a room's presence kept its last good
      // state because the host stayed busy through the retries.
      const { channels, sections = [], dms = [], server } = listReply;
      let partial = roster === 'partial';
      if (current !== store || !(navigator.onLine || current.offlineView) || offlineStale()) return;
      // A newer list that says otherwise was applied (here or by an access
      // check) since this pass's: it draws nothing from its older one, and
      // another pass runs. Checked after every wait, up to the sidebar and
      // selection. A newer list saying the same changes nothing it draws
      // (so frequent refreshes cannot starve the sidebar). Its read states
      // are left out: each list's are applied when it arrives (applyAccess,
      // newest state wins), and they differ in every list (`sampled_ms`).
      const drawn = (list) => JSON.stringify({ ...list, read_state: undefined });
      const sent = drawn(listReply);
      const outdated = () => {
        if ((fresh && current.listApplied === n) || drawn(current.listLatest) === sent) return false;
        refreshAgain = true;
        return true;
      };
      if (outdated()) return;
      applyServerProfile(current, server);
      profiles = new Map(directory.members.map((m) => [m.member_id, m]));
      const rankWas = settings.me.rank;
      // A rank change is a role change: what it allows (manage_messages
      // for Delete and Pin, and the rest) is read before the new rank is
      // drawn, when this pass didn't read it already.
      const rankNow = directory.members.find((m) => m.member_id === settings.me.member_id)?.rank;
      const needMovePerms = !!media?.pendingMove && channels.some((c) => c.channel_id === media.pendingMove.to && c.accessible) && !mgmt?.state?.channels?.has(media.pendingMove.to);
      if ((((rankNow && rankNow !== rankWas) && !readPerms) || needMovePerms) && mgmt && !current.offlineView) {
        await retryBusy(() => mgmt.loadPermissions()).catch(() => { permsStale = true; });
        if (current !== store) return;
      }
      settings.update(channels, sections, directory.members);
      // What this member may do changed: open surfaces offering the old
      // rank's actions close.
      if (settings.me.rank !== rankWas) permissionsChanged();
      members = new Map(directory.members.map((m) => [m.member_id, m.display_name]));
      refreshMemberCard();
      const accessible = channels.filter((c) => c.accessible);
      dmList = (Array.isArray(dms) ? dms : []).map((d) => ({
        channel_id: d.channel_id,
        kind: 'text',
        name: d.peer_name || members.get(d.peer_id) || 'Direct Message',
        accessible: true,
        isDm: true,
        peer_id: d.peer_id,
        peer_avatar_hash: d.peer_avatar_hash || null,
      }));
      notifyListedArrivals();
      media.retainRooms(accessible.filter((c) => c.kind === 'voice').map((c) => c.channel_id));
      share.retainRooms(accessible.filter((c) => c.kind === 'voice').map((c) => c.channel_id));
      const text = accessible.filter((c) => c.kind === 'text');
      const rooms = accessible.filter(c => c.kind === 'voice');
      const unsectionedText = accessible.filter((c) => (c.section_id ?? null) === null && c.kind === 'text');
      const unsectionedVoice = accessible.filter((c) => (c.section_id ?? null) === null && c.kind === 'voice');
      // Channels in no section: named by kind, unless a section already has
      // that name (a deleted section's channels land here, rc.4).
      const loose = (label) => sections.some((s) => s.name.trim().toLowerCase() === label.toLowerCase()) ? 'Other ' + label.toLowerCase() : label;
      const sectionSpecs = [
        ...(unsectionedText.length ? [{ name: loose('Text channels'), entries: unsectionedText, showEmpty: false, kind: 'text' }] : []),
        ...(unsectionedVoice.length ? [{ name: loose('Voice channels'), entries: unsectionedVoice, showEmpty: false, kind: 'voice' }] : []),
        ...sections.map((s) => ({
          name: s.name,
          entries: accessible.filter((c) => c.section_id === s.section_id),
          showEmpty: true,
          section_id: s.section_id,
        })),
      ];
      // Fetch every room's presence first: when nothing the sidebar shows has
      // changed, the existing #channels DOM is kept as-is so hover states and
      // hover-revealed actions never blink on periodic refreshes.
      const visibleRooms = new Set(rooms.map(c => c.channel_id));
      const presences = new Map();
      // The rooms asked for are read together; the others keep their last
      // reading (one that was never read is asked for too).
      const asked = rooms.filter((room) => scope === 'all' || scope.has(room.channel_id) || !lastPresence.has(room.channel_id));
      // A reply asked for before the host confirmed our leave can't put us back.
      const fence = leaveFence();
      const answers = new Map(await Promise.all(asked.map((room) => retryBusy(() => current.host('presence', { channel: room.channel_id }))
        .then((reply) => [room.channel_id, { reply: sinceLeave(fence || leaveFence(), room.channel_id, reply) }], (error) => [room.channel_id, { error }]))));
      for (const room of rooms) {
        const answer = answers.get(room.channel_id);
        if (current !== store || !(navigator.onLine || current.offlineView) || outdated() || offlineStale()) return;
        if (!answer) {
          presences.set(room.channel_id, { presence: lastPresence.get(room.channel_id) });
        } else if (answer.reply) {
          // A reply older than the one already applied keeps the newer one.
          const presence = newerPresence(current, room.channel_id, answer.reply) ? answer.reply : (lastPresence.get(room.channel_id) ?? answer.reply);
          presences.set(room.channel_id, { presence });
          lastPresence.set(room.channel_id, presence);
        } else {
          const e = answer.error;
          if (e.message === 'forbidden' || e.message === 'not_found') {
            visibleRooms.delete(room.channel_id); continue;
          }
          if (['unauthenticated','member_removed','signed out'].includes(e.message)) throw e;
          // A busy host keeps the room as it was last seen.
          partial = true;
          const last = lastPresence.get(room.channel_id);
          presences.set(room.channel_id, last ? { presence: last } : { unavailable: true });
        }
      }
      const signature = channelsSignature(sectionSpecs, rooms, presences, visibleRooms);
      const reuse = channelsView.store === current && channelsView.signature === signature &&
        channelsView.groups.length > 0 && channelsView.groups.every((g) => g.parentNode === $('channels'));
      let groups = channelsView.groups;
      if (reuse) {
        for (const room of rooms) {
          const entry = presences.get(room.channel_id);
          if (entry?.presence) media.refreshRoomData(room.channel_id, entry.presence, members);
        }
      } else {
        const roomNodes = new Map();
        groups = sectionSpecs.map((section, index) => {
          const node = element('section', '', 'channel-section');
          const key = section.name.toLowerCase();
          if (section.entries.length || section.showEmpty) {
            // Collapsible heading (mockup .sec). Collapsed sections keep the
            // open channel visible; the choice is kept per device.
            const heading = element('h2', '', 'sec');
            const toggle = element('button', '', 'sec-toggle');
            toggle.type = 'button';
            const listId = 'section-' + index;
            node.id = listId;
            toggle.setAttribute('aria-controls', listId);
            toggle.append(svgUse('down', 'sec-chevron'), element('span', section.name));
            const collapsed = collapsedSections.has(key);
            node.classList.toggle('is-collapsed', collapsed);
            toggle.setAttribute('aria-expanded', String(!collapsed));
            toggle.onclick = () => {
              const now = !node.classList.contains('is-collapsed');
              node.classList.toggle('is-collapsed', now);
              toggle.setAttribute('aria-expanded', String(!now));
              if (now) collapsedSections.add(key); else collapsedSections.delete(key);
              try { localStorage.setItem(collapsedKey, JSON.stringify([...collapsedSections])); } catch {}
            };
            heading.append(toggle);
            node.append(heading);
            // Its "+" and menu, and dragging (rc.4, manage_channels).
            mgmt?.decorateSection(node, heading, section);
          }
          for (const c of section.entries) {
            if (c.kind === 'voice' && !visibleRooms.has(c.channel_id)) continue;
            const button = element('button', '');
            button.type = 'button';
            if (c.isDm) {
              button.className = 'dm-channel';
              button.append(
                settings.badge('member', profiles.get(c.peer_id) || { member_id: c.peer_id, display_name: c.name, avatar_hash: c.peer_avatar_hash }, c.name),
                element('span', c.name, 'channel-name'),
              );
            } else {
              button.append(settings.badge('channel', c), element('span', c.name, 'channel-name'));
              if (c.private) button.title = c.name + ' · private';
            }
            button.dataset.id = c.channel_id;
            button.append(element('span', '', 'current-mark'));
            if (!c.isDm) mgmt?.decorateChannel(button, c);
            // Notifications for this channel: right-click, or the context
            // menu key (Shift F10) on the focused row. A voice room's row is
            // its Join button (`join:<id>`: the call's setup dialog goes back
            // to it).
            button.dataset.ctl = (c.kind === 'voice' ? 'join:' : 'chan:') + c.channel_id;
            button.setAttribute('aria-haspopup', 'menu');
            button.setAttribute('aria-expanded', 'false');
            button.addEventListener('contextmenu', (e) => { e.preventDefault(); openNotifyMenu(c, button, e); });
            if (c.kind === 'text') {
              button.onclick = () => { selectChannel(c); setDrawer(); };
              node.append(button);
            } else {
              const group = element('div', '', 'live-room');
              group.dataset.roomName = c.name;
              group.id = 'voice-room-' + c.channel_id;
              button.className = 'voice-channel';
              button.dataset.action = 'join-voice';
              button.title = 'Join ' + c.name;
              button.disabled = true;
              button.onclick = () => { selectChannel(c); setDrawer(); if (media.call?.channel !== c.channel_id) media.joinExplicit(c.channel_id); };
              group.append(button);
              node.append(group);
              roomNodes.set(c.channel_id, group);
            }
          }
          return node;
        });
        // Create section, at the list's foot (rc.4, manage_channels).
        const foot = mgmt?.listFooter();
        if (foot) { const wrap = element('div', '', 'channels-foot'); wrap.append(foot); groups.push(wrap); }
        for (const room of rooms) {
          const group = roomNodes.get(room.channel_id);
          const entry = presences.get(room.channel_id);
          if (!group || !entry) continue;
          if (entry.unavailable) {
            group.querySelector('button').title = 'Presence unavailable';
            media.markRoomUnavailable(room.channel_id);
            continue;
          }
          const presence = entry.presence;
          const tracks = presence.tracks || [];
          const videoIds = new Set(
            tracks.filter((t) => t.kind === 'video' && t.rendition_of == null).map((t) => t.member_id),
          );
          // The room's rows: who is in voice, then who shares here without
          // being in voice. The sidebar keeps the stream rows hidden, so a
          // sharer's row and its LIVE tag are the way to watch from here.
          const inVoice = presence.voice_members ?? presence.members ?? [];
          const occupants = [...inVoice, ...[...videoIds].filter((id) => !inVoice.includes(id))];
          const micIds = new Set(
            tracks.filter((t) => t.kind === 'audio' && t.audio_kind === 'microphone').map((t) => t.member_id),
          );
          if (inVoice.length) {
            const roomBtn = group.querySelector('.voice-channel');
            roomBtn.append(element('span', String(inVoice.length), 'channel-meta tabular'));
          }
          const people = element('div', '', 'room-members');
          for (const id of occupants) {
            const name = members.get(id) || 'Member';
            const member = element('div', '', 'room-member');
            member.dataset.memberId = String(id);
            const previewState = presence.voice_preview?.version === 1 && presence.voice_preview.members?.find(m => m.member_id === id);
            const serverMuted = previewState?.server_muted === true || (presence.server_muted_members || []).includes(id);
            member.dataset.previewSpeaking = String(previewState?.speaking === true);
            const speakingNow = !!(previewState?.speaking || media?.speakingMembers?.has(id));
            if (media?.speakingShown ? media.speakingShown(id, speakingNow) : speakingNow) member.classList.add('is-speaking');
            const icons = element('span', '', 'icons');
            // The avatar and name are one button (profile card), so the row
            // works from the keyboard; LIVE stays a separate control.
            const open = element('button', '', 'occupant-open');
            open.type = 'button';
            open.append(settings.badge('member', profiles.get(id), name), element('span', name, 'occupant-name'));
            open.setAttribute('aria-haspopup', 'dialog');
            open.setAttribute('aria-expanded', 'false');
            open.dataset.ctl = 'room:' + room.channel_id + ':member:' + id;
            member.append(open, icons);
            const self = id === settings.me.member_id;
            member.dataset.roomId = String(room.channel_id);
            member.toggleAttribute('data-self', self);
            member.toggleAttribute('data-share-only', Array.isArray(presence.voice_members) && !inVoice.includes(id));
            member.toggleAttribute('data-server-muted', serverMuted);
            member.toggleAttribute('data-reported-muted', previewState?.muted === true);
            member.toggleAttribute('data-unknown-mic', !self && !micIds.has(id) && typeof previewState?.muted !== 'boolean');
            open.dataset.name = name + (self ? ' (you)' : '');
            paintOccupant(member);
            if (videoIds.has(id)) {
              // LIVE before you join: watch from here (the room's own watch
              // action, so the stage and the sidebar stay in step).
              // Someone else's tag reads Watch under the pointer or the
              // keyboard (rc.8): the row and the tag both watch.
              const live = element('button', '', 'occupant-live-tag');
              live.type = 'button';
              live.dataset.memberId = String(id);
              live.dataset.ctl = open.dataset.ctl + ':live';
              live.append(element('span', 'LIVE', 'live-word'));
              if (!self) {
                live.firstElementChild.prepend(svgUse('eye', 'watch-eye'), svgUse('minus', 'watch-limit'));
                live.append(element('span', 'Watch', 'watch-word'));
              }
              live.onclick = (e) => {
                e.stopPropagation();
                const watch = liveWatchAction(live);
                if (!self && replaceFromTag(live)) return;
                if (watch && !watch.disabled) watch.click();
                else { selectChannel(room); setDrawer(); }
                syncLiveTags();
              };
              icons.append(live);
            }
            // A mouse click on a live person's row watches their stream
            // (rc.8), as the Watch their tag shows under the pointer says.
            // Otherwise (watched already, your own row) the name opens the
            // profile and the rest of the row the room. From the keyboard the
            // name stays the profile (the tag is the Watch), and the row's
            // menu (right-click) always has Profile.
            const liveTag = !self && member.querySelector('.occupant-live-tag');
            const watchFromRow = () => {
              const watch = liveTag && liveWatchAction(liveTag);
              if (!watch || watch.disabled || watch.getAttribute('aria-pressed') === 'true') return false;
              if (replaceFromTag(liveTag)) return true;
              watch.click(); syncLiveTags();
              return true;
            };
            open.onclick = (e) => {
              e.stopPropagation();
              const mouse = e.pointerType ? e.pointerType === 'mouse' : !touchSidebar();
              if (e.detail > 0 && (navIsDrawer() || mouse) && watchFromRow()) return;
              openMemberCard(id, open, e);
            };
            member.onclick = () => { if (!watchFromRow()) { selectChannel(room); setDrawer(); } };
            member.oncontextmenu = (e) => { e.preventDefault(); openMemberMenu(id, open, e); };
            // Dragged to another room by those with Move members (rc.8).
            mgmt?.decorateOccupant(member, id, room.channel_id);
            people.append(member);
          }
          if (people.childElementCount) group.append(people);
          media.renderRoom(group, room, presence, members);
          share.renderRoom(group, room, presence);
        }
      }
      if (current !== store || !(navigator.onLine || current.offlineView) || outdated() || offlineStale()) return;
      const retainedRooms = [...visibleRooms];
      media.retainRooms(retainedRooms); share.retainRooms(retainedRooms);
      if (!current.offlineView && navigator.onLine) {
        media.handleOnlineValidated(retainedRooms, { authoritative: scope === 'all' && !partial && !refreshAgain, pass });
      }
      if (lastOnlineMembers.length) drawOnlineMembers(lastOnlineMembers);
      refreshMemberCard();
      if (!reuse) {
        const focused = document.activeElement?.closest('#channels button');
        const focusedId = focused?.closest('.live-room')?.id;
        $('channels').replaceChildren(...groups);
        channelsView = { store: current, signature, groups };
        if (focused?.dataset.ctl) {
          const key = focused.dataset.ctl;
          const target = byCtl(key, null, $('channels')) || (key.endsWith(':live') &&
            (byCtl(key.slice(0, -5), null, $('channels')) || document.getElementById(focusedId)?.querySelector('.voice-channel')));
          if (target) target.focus({ preventScroll: true });
        }
        else if (focusedId) document.getElementById(focusedId)?.querySelector('[data-action="' + focused.dataset.action + '"]')?.focus({preventScroll:true});
        else if (focused?.dataset.id) $('channels').querySelector('[data-id="' + focused.dataset.id + '"]')?.focus({preventScroll:true});
      }
      renderInbox();
      paintUnread();
      mgmt?.syncVoiceInviteMarks?.();
      const allSelectable = [...accessible, ...dmList];
      // A room invite opens its room once (WP7), when this member may see it.
      const invited = pendingRoom != null && rooms.find(c => c.channel_id === pendingRoom && visibleRooms.has(c.channel_id));
      if (pendingRoom != null) {
        const join = pendingJoin;
        setPendingRoom(null);
        if (invited) { selectChannel(invited); if (join) media?.joinExplicit(invited.channel_id); }
      }
      const selected = allSelectable.find(c => c.channel_id === channel?.channel_id && (c.kind === 'text' || visibleRooms.has(c.channel_id)));
      const resumed = resumePlace.get(current);
      resumePlace.delete(current);
      if (!selected) selectChannel((resumed && allSelectable.find(c => c.channel_id === resumed.channel && (c.kind === 'text' || visibleRooms.has(c.channel_id))))
        ?? text[0] ?? dmList[0] ?? rooms.find(c => visibleRooms.has(c.channel_id)));
      else {
        channel = selected;
        $('channel-name').textContent = selected.name;
        sidebarRow(selected.channel_id)?.setAttribute('aria-current','page');
      }
      paintUnread();
      mgmt?.syncVoiceInviteMarks?.();
      publishUnread();
      readNotifyReady = true;
      flushMarks(current);
      // The open channel and the recently opened first; the rest in the
      // background (rc.3 PERF-04). Nothing to sync while offline.
      if (!current.offlineView) await current.sync({ first: [...new Set([channel?.channel_id, ...current.recent()])].filter(Number.isSafeInteger).slice(0, 6) });
      if (current !== store) return;
      await renderFeed();
      if (pendingLink && current === store) followLink(pendingLink === linkAtStart);
      if (pendingInbox && current === store) { pendingInbox = false; openInbox({ drawer: true }); }
      if (current === store) crossDm.load();
      // A notice shown while this refresh ran (an invite check, an
      // upload limit) stays; the sync time waits for the next refresh.
      markSynced(partial);
      // Clears "Loading channels…" unless a newer notice arrived meanwhile.
      if (statusStamp === notices && lastStatusText && !lastStatusKept) status('');
      syncWorkspaceChrome();
      return partial ? 'partial' : 'ok';
    } catch (e) {
      handleError(e, current);
      return isBusy(e) ? 'busy' : 'error';
    }
  }
}


const resumePlace = new WeakMap();
function retireUnusedSession(token, pin) {
  // Revoke only the fresh token. Store.signOut would also purge local drafts.
  NoiseOffline.request('account', { op: 'sign_out' }, { token, pin }).catch(() => {});
}
async function connect(
  token,
  pin,
  attempt,
  isCurrent = () => true,
  guest = null,
  locked = null,
  { remember = 'keep', createdAt = null, expiresAt = null, expectedMember = null } = {},
) {
  // Opening the store asks the host who this is first: a busy host is asked
  // again, as the join or sign-in before it was (a guest just admitted
  // otherwise saw "The host is busy" with the join already done).
  const current = await retryBusy(() => NoiseOffline.open(token, { autoSync: false, serverPin: pin }), CONNECT_RETRIES);
  let who;
  try {
    // The store asked the host a moment ago: its answer is used (rc.3
    // PERF-04, one whoami at start).
    who = current.recentWho() ?? await retryBusy(() => current.host('account', { op: 'whoami' }), CONNECT_RETRIES);
  } catch (e) {
    current.close();
    throw e;
  }
  if (attempt !== sessionAttempt || !isCurrent()) {
    current.close();
    if (locked) retireUnusedSession(token, locked.pin);
    return;
  }
  if (expectedMember != null && (who.member_id !== expectedMember || !who.username || current.pin !== pin)) {
    current.close();
    throw Error('This saved sign-in doesn’t match your account. Sign in again.');
  }
  let place;
  let endedMedia = null;
  if (locked) {
    // p is the server pin and member id from whoami. A reused username,
    // cached offline view or superseded session cannot inherit drafts.
    if (store !== locked || !sessionLocked || current.view || current.offlineView || current.p !== locked.p) {
      current.close();
      retireUnusedSession(token, locked.pin);
      throw Error('This session couldn’t be verified. Try again or use a different account.');
    }
    endedMedia = { ...lockedMedia };
    place = feedPlace();
    if (lockedPlace && lockedPlace.channel === place.channel && !lockedPlace.pinned && place.pinned) {
      place = { ...lockedPlace };
    }
    place.caret = [$('message').selectionStart, $('message').selectionEnd];
    keepChannelDraft();
    resumePlace.set(current, place);
    forgetGuest(locked.token).catch(() => {});
    loginScreen('', true);
  }
  voiceStatusKnown = false;
  store = current;
  current.onDmRedirected = (channelId, err) => { if (store === current) crossDm.sendRefused(channelId, err); };
  renderUpdate();
  scopeFavorites(current.p);
  media = new RoomMedia(current, who.member_id, $('room-media'), (e) => handleError(e, current));
  emojiCache = new CustomEmojiCache(current);
  // Settings saves wait for a refresh so the page shows the change; the
  // outcome ('ok', 'partial', 'busy', 'error') tells a saved change apart
  // from a refresh the host delayed or only partly answered.
  settings = new Settings(current, who, async () => {
    await refreshing;
    return store === current ? await refresh() : 'ok';
  }, media);
  settings.showWindowsUpdate = showWindowsUpdate;
  settings.onExtrasChanged = async () => {
    await refreshExtras(current);
    if (store === current) renderFeed().catch(() => {});
  };
  // A queued draft or a failed join is not a conversation. Wait for a
  // confirmed send, or leaving a connected call, before making an offer.
  const canOffer = () => current === store && readNotifyReady && !sessionLocked && !current.offlineView && !pageHidden &&
    !media.call && !media.pendingMove && !media.prompt && !share?.active && !invitePage.open;
  const offerAfterConversation = () => {
    if (!canOffer()) return;
    settings.offerPhone?.(askNotifications, canOffer, status);
    offerDesktopNotifications();
    offerDesktopApp();
  };
  current.addEventListener('messagesent', offerAfterConversation);
  media.onConversationEnd = offerAfterConversation;
  media.onMessage = id => openDirectMessage(id);
  media.canInvite = () => !$('invite-friend').hidden;
  media.liveAnnouncementChannel = id => {
    if (settings.channels.find(c => c.channel_id === id)?.private) return null;
    const first = settings.channels.filter(c => c.kind === 'text' && !c.private && !c.isDm).sort((a,b) => a.channel_id - b.channel_id)[0];
    return first?.accessible ? first.name : null;
  };
  media.invite = (room) => openInvite(room ?? null);
  media.recentInRoom = (id) => recentInRoom(id);
  // rc.4: roles, permissions, moderation, voice invites, channel management.
  mgmt = createManagement({
    onVoiceInvite: (invite) => notifyVoiceInvite(invite),
    onVoiceInviteSent: () => interactionCue('sent'),
    store: () => (store === current ? current : null),
    me: () => settings?.me,
    members: () => settings?.members || [],
    channels: () => settings?.channels || [],
    sections: () => settings?.sections || [],
    badge: (kind, row, name) => settings.badge(kind, row, name),
    memberName: (id) => members.get(id),
    openMenu: (anchor, at, label, entries) => openContextMenu(anchor, at, label, entries),
    refresh: () => (store === current ? refresh() : Promise.resolve()),
    // Each management notice answers what the reader just did; the refresh
    // it starts must not clear it as stale.
    status: (text) => { if (store === current) status(text, { kept: true }); },
    toast: (text) => { if ($('settings-editor').open) settings?.toast(text); else status(text); },
    announce: (text) => media?.announce?.(text),
    media: () => media,
    serverName,
    openChannel: (c) => { selectChannel(c); setDrawer(); },
    joinVoice: (id) => joinVoiceRoom(id),
    openLinkInvite: (id) => openInvite(id ?? null),
    canLinkInvite: () => !$('invite-friend').hidden,
    encodePicture,
    onPermissions: () => permissionsApplied(current),
    syncInviteRows,
  });
  settings.can = (perm) => mgmt.can(perm);
  settings.management = mgmt;
  media.canInviteVoice = (id) => !!mgmt && !!settings?.channels?.some((c) => c.channel_id === id);
  media.inviteVoice = (id, from) => mgmt.openVoiceInvite(id, from);
  media.inviteVoiceBlock = (id) => mgmt.inviteVoiceBlock(id);
  media.joinBlocked = joinBlock;
  media.joinUnsure = (id) => !!mgmt?.state.loaded && !mgmt.state.channels.has(id) && !mgmt.canIn(id, 'view_channels') &&
    !!settings?.channels?.some((c) => c.channel_id === id && c.accessible);
  media.serverMuted = () => !!settings?.me?.server_muted;
  media.onMicFeedback = message => { if (store === current) status(message, {kept:true}); };
  media.onMemberMenu = (id, anchor, e) => openMemberMenu(id, anchor, e);
  media.onStreamMenu = (view, e) => openContextMenu(view.figure, pointAt(e), view.name + '’s stream', media.streamMenu(view));
  media.onStreamMore = (anchor, entries) => openContextMenu(anchor, null, 'More playback controls', entries);
  media.clientId = () => presenceClient;
  media.silenceCues = () => store !== current || sessionLocked || pageHidden;
  media.onEntrance = call => {
    const id = settings?.entranceId;
    if (store !== current || sessionLocked || media.call !== call || !id || !soundboardClips.some(c => c.clip_id === id)) return;
    current.host('soundboard', { op:'play', channel_id:call.channel, clip_id:id }).catch(() => {
      if (store === current && media?.call === call) status('Couldn’t play your entrance sound.');
    });
  };
  media.watchOrigin = () => channel && ({id: channel.channel_id, label: (channel.kind === 'text' && !channel.isDm ? '#' : '') + channel.name});
  media.restoreOrigin = origin => {
    const target = [...settings.channels, ...dmList].find(c => c.channel_id === origin.id && c.accessible !== false);
    if (target) {
      selectChannel(target); setDrawer();
      if (target.kind === 'text') $('message').focus({preventScroll:true});
    }
  };
  media.openPreferences = () => settings.open('media');
  media.onOpenSoundboard = (btn) => { openSoundboardPopover(btn).catch(() => {}); };
  media.onClaimVoice = async (call, listening) => {
    if (store !== current) return false;
    await refreshOnline(current, { call, listening });
    return store === current && media?.call === call && !!call.voiceId;
  };
  media.memberBadge = id => settings.badge('member', profiles.get(id), members.get(id) || 'Member');
  media.overlayHash = id => profiles.get(id)?.avatar_hash || '';
  media.overlayAvatar = (id, hash) => settings.overlayAvatar(id, hash);
  media.memberRole = id => roleLabelFor(id);
  media.onInspectMember = (id, el, e) => openMemberCard(id, el, e);
  media.serverName = serverName;
  media.openRoom = id => {
    const room = settings.channels.find(c => c.channel_id === id && c.accessible);
    if (room) { selectChannel(room); setDrawer(); }
  };
  media.onStateChange = () => {
    if (store !== current) return;
    drawVoiceTransfer();
    const call = media.call;
    if (call?.voiceId && call.connected && call.voiceMode !== voiceMode(call)) {
      call.voiceMode = voiceMode(call);
      refreshOnline(current, null, true);
    }
    // In the room now, however joined: its invite cards go.
    if (media.call?.connected) mgmt?.clearInvitesFor(media.call.channel);
    if (lastOnlineMembers.length && navigator.onLine) drawOnlineMembers(lastOnlineMembers);
    refreshMemberCard();
    syncWorkspaceChrome();
  };
  media.onTheaterChange = () => {
    if (store === current) { syncRosterVisibility(); syncNavFold(); syncVoiceChatLayout(); }
  };
  media.onRoomChange = async () => {
    if (sessionLocked || current !== store) return;
    await refreshOnline(current, null, true);
    await refreshing;
    if (store === current && navigator.onLine && !pageHidden) refresh();
  };
  media.onRequestRefresh = () => {
    if (store === current && !sessionLocked && navigator.onLine && !pageHidden) {
      permsStale = true;
      requestRefresh();
    }
  };
  media.setVolumes(settings.prefs);
  media.setNativePlayback(settings.prefs.nativePlayback);
  // Both native media helpers authenticate through the store's session gate.
  media.getNativeCredentials = () => {
    const locked = current.gateError();
    if (locked) throw locked;
    return { pin: current.pin, session: token };
  };
  share = new ScreenShare(current, settings.prefs, media.getNativeCredentials);
  let wasSharing = false;
  media.reportQuality = qualityReporter(current, () => store === current && !sessionLocked &&
    settings.prefs.streamReports === true, undefined,
    () => !media.networkOffline && !media.hostDown && navigator.onLine,
    view => media.rooms.get(view.channel)?.gameReports && media.game?.view === view ? media.game.peer.pc : null);
  share.onStopReporting = media.reportQuality.stop;
  share.onStateChange = () => {
    renderUpdate();
    if (store === current) {
      const live = !!share.active?.live;
      if (live && share.active.metrics) {
        const sender = share.active;
        const room = media.rooms.get(sender.channel);
        const publication = room?.tracks.find(t => t.kind === 'video' && t.track === sender.track && t.member_id === media.memberId);
        media.reportQuality(room, sender, publication, true);
      }
      if (live !== wasSharing) {
        wasSharing = live;
        interactionCue(live ? 'share' : 'stop');
      }
      media.drawStage();
      media.onStateChange?.();
    }
  };
  share.room = id => media.rooms.get(id);
  share.memberId = () => media.memberId;
  share.ownerName = () => settings?.me?.display_name || '';
  share.announce = message => media.announce(message);
  share.blocked = (id, { quiet = false } = {}) => {
    const channel = media.call?.channel ?? media.pendingMove?.to ?? remoteVoice?.channel_id;
    if (channel == null || channel === id) return false;
    if (!quiet) status('Share in your call’s channel or leave the call first.');
    return true;
  };
  share.openRoom = id => media.openRoom?.(id);
  share.bannerParent = () => media.stage;
  media.screenShare = share;
  const installCall = window.noiseMac ? installMacCall
    : window.__noiseDesktop?.reportVoiceState ? installWindowsTray : installCallSleep;
  installCall(media, {
    valid: () => store === current && !sessionLocked,
    remoteVoice: () => remoteVoice,
    verifyVoice: () => refreshOnline(current, null, true),
  });
  clearSessionExpiry();
  // Attach all store event listeners synchronously before any async storage
  // work so a lock, sign-out, or removal from another tab is never missed.
  current.addEventListener('change', () => {
    if (store === current) renderFeed().catch((e) => handleError(e, current));
  });
  // Any finished sync of a channel (one an event asked for, a full refresh)
  // reconciles its held GIF tiles once it covers the channel's last event.
  current.addEventListener('invalidate', (e) => {
    if (store === current) invalidateChannel(e.detail.channel, e.detail.reason);
  });
  // This profile signed out: here (when the local purge commits; the
  // host's answer comes later) or in another tab.
  current.addEventListener('signedout', (e) => {
    if (store !== current) return;
    dropSession(current.token);
    loginScreen(e.detail?.local ? SIGNING_OUT : 'Signed out in another tab. Sign in again.');
  });
  // A refusal here, not classified yet: gated, without the banner.
  current.addEventListener('gated', () => { if (store === current) lockSession(false); });
  // The session was locked here or in another tab of this profile.
  current.addEventListener('locked', () => { if (store === current) lockSession(); });
  // A permission check confirmed access after a denial: drawn again.
  current.addEventListener('access', (e) => {
    if (store !== current) return;
    const c = e.detail.channel;
    // A renewed lease or access confirmed again: the channel's read state,
    // which this page dropped, comes back.
    const dropped = lapsedChannels.delete(c) || revokedChannels.has(c);
    if (dropped && !readStates.has(c) && !sessionLocked) {
      const gen = accessGen;
      current.host('history', { op: 'read_state', channel_ids: [c] })
        .then((r) => { if (store === current) applyReadStates(r?.read, { gen }); }, () => {});
    }
    if (!revokedChannels.delete(c)) return;
    if (channel?.channel_id === c) renderFeed().catch(() => {});
  });
  // This member was removed (the host said so here or in another tab; the
  // purge runs on apart): the sign-in screen, whatever state the page is in
  // (locked or locking included).
  current.addEventListener('removed', () => {
    if (store !== current) return;
    const last = { token: current.token, pin: current.pin, since: current.eventSeq ?? 0, me: { id: settings?.me?.member_id, server: serverName() } };
    dropSession(current.token);
    loginScreen(REMOVED);
    // No reason yet (another request saw the removal before the event
    // wait): the host still hands this session its kick or ban event.
    if ($('removed-screen').hidden && last.token && Number.isSafeInteger(last.me.id)) lastWord(last).catch(() => {});
  });
  // An outbox item discarded here or in another tab: what shows it closes.
  current.addEventListener('discarded', (e) => {
    if (store !== current) return;
    if (lightboxOutbox != null && lightboxOutbox === e.detail.id) closeLightbox();
    syncUnsent();
    renderFeed().catch(() => {});
  });
  // W242: a pending deletion was refused by the host, sent, or undone.
  current.addEventListener('deletefailed', (e) => {
    if (store !== current) return;
    deleteUndoStack = deleteUndoStack.filter((x) => x.id !== e.detail?.id);
    current.outbox().then((items) => {
      if (store === current) syncDeleteUndoToast(items.filter((o) => o.kind === 'delete'));
    }).catch(() => {});
    status(e.detail?.reason === 'forbidden'
      ? 'Couldn’t delete that message. You no longer have permission to delete it.'
      : 'Couldn’t delete that message. The server didn’t accept it.', { kept: true });
    renderFeed().catch(() => {});
  });
  for (const ev of ['deletesent', 'deleteundone']) {
    current.addEventListener(ev, (e) => {
      if (store !== current) return;
      deleteUndoStack = deleteUndoStack.filter((x) => x.id !== e.detail?.id);
      current.outbox().then((items) => {
        if (store === current) syncDeleteUndoToast(items.filter((o) => o.kind === 'delete'));
      }).catch(() => {});
      renderFeed().catch(() => {});
    });
  }
  // Its content changes signal first, for every channel (noteSynced).
  current.addEventListener('synced', (e) => {
    if (store !== current) return;
    // Also a sync another tab of this profile committed (detail.remote).
    const { channel: c, changed } = e.detail;
    // The channel's history revision moves (a search's window asked for
    // before is installed only if this did not touch its rows), then the
    // content signal (also for the window's rows), then why rows went
    // (work package 6: a thread's root, a pin), then search's results: all
    // from the host's word, cached here or not (e.detail.host).
    contextWindow.touch(c, e.detail);
    contextWindow.policy(c, e.detail.retention);
    noteSynced(c, changed, e.detail);
    noteGone(c, e.detail);
    // The window's rows take the host's rows whole (reactions too, which
    // the content signal leaves out); edits set aside from it follow.
    contextWindow.update(c, e.detail);
    windowDraftsSynced(c, e.detail);
    search.synced(c, e.detail);
    // The rows it wrote are drawn now from storage, not after the writer's
    // whole sync (another tab's 'change' comes at its end).
    if (changed?.size && channel?.channel_id === c) renderFeed().catch((err) => handleError(err, current));
    confirmGifs(current, c).catch(() => {});
    // After the page has acted on it: browser tests time frames by it.
    window.dispatchEvent(new CustomEvent('noise:synced', { detail: { channel: c } }));
  });
  applyWho(current, who);
  $('entry').hidden = true;
  invitePage.forget();
  $('panes').hidden = false;
  $('password').value = '';
  $('invite-link').value = '';
  setDrawer();
  syncWorkspaceChrome();
  // Catch a lock or removal broadcast that arrived before listeners attached.
  if (current.removedNow) {
    dropSession(current.token);
    loginScreen(REMOVED);
    return;
  }
  if (current.lockedNow && !current.view) lockSession();
  let sessionMeta = null;
  let rememberSaveFailed = false;
  let guestSaveFailed = false;
  if (current.view || sessionLocked) {
    forgetGuest(token).catch(() => {});
    forgetRememberedSession(token).catch(() => {});
  } else if (guest) {
    if (remember === 'clear') {
      await forgetRememberedSession().catch(() => {});
      if (store !== current) {
        current.close();
        return;
      }
    }
    const guestSaved = await rememberJoinedGuest(guest);
    if (store !== current) {
      if (guestSaved) forgetGuest(token).catch(() => {});
      current.close();
      return;
    }
    if (sessionLocked) {
      if (guestSaved) forgetGuest(token).catch(() => {});
    } else if (!guestSaved && (!window.__noiseDesktop || isMacApp())) {
      guestSaveFailed = true;
    }
  } else if (!window.__noiseDesktop) {
    if (remember === 'save') {
      try {
        sessionMeta = await saveRememberedSession({ token, pin: current.pin, expiresAt });
      } catch {
        rememberSaveFailed = true;
        await forgetRememberedSession().catch(() => {});
        const fallbackNow = Date.now();
        if (Number.isFinite(expiresAt) && expiresAt > fallbackNow) {
          sessionMeta = {
            createdAt: fallbackNow,
            expiresAt: Math.min(expiresAt, fallbackNow + REMEMBER_SESSION_MS),
          };
        }
      }
      if (store !== current) {
        if (!rememberSaveFailed && sessionMeta) forgetRememberedSession(token).catch(() => {});
        current.close();
        return;
      }
      await forgetGuest(null).catch(() => {});
      if (store !== current) {
        if (!rememberSaveFailed && sessionMeta) forgetRememberedSession(token).catch(() => {});
        current.close();
        return;
      }
      if (sessionLocked) {
        if (!rememberSaveFailed && sessionMeta) forgetRememberedSession(token).catch(() => {});
        sessionMeta = null;
      }
    } else if (remember === 'clear') {
      await forgetGuest(null).catch(() => {});
      await forgetRememberedSession().catch(() => {});
      if (store !== current) {
        current.close();
        return;
      }
    } else if (expiresAt != null) {
      sessionMeta = { createdAt, expiresAt };
    }
  } else {
    if (Number.isFinite(expiresAt)) {
      const start = createdAt ?? Date.now();
      sessionMeta = { createdAt: start, expiresAt: Math.min(expiresAt, start + REMEMBER_SESSION_MS) };
    }
    if (remember === 'clear' || remember === 'save') {
      await forgetGuest(null).catch(() => {});
      await forgetRememberedSession().catch(() => {});
      if (store !== current) {
        current.close();
        return;
      }
    }
  }
  const tabPayload = sessionMeta?.expiresAt != null
    ? { token, pin: current.pin, createdAt: sessionMeta.createdAt, expiresAt: sessionMeta.expiresAt }
    : { token, pin: current.pin };
  if (isMacApp()) {
    // Arm the deadline before an asynchronous Keychain prompt.
    if (sessionMeta?.expiresAt != null && !sessionLocked) scheduleSessionExpiry(current, sessionMeta.expiresAt);
    // The Mac host keeps an outage sign-in in memory for this launch only.
    // Never use tab storage or extend the original deadline.
    if (!sessionLocked && !current.view && !current.offlineView && who.username && remember !== 'keep') {
      try {
        if (!sessionMeta || await window.__noiseDesktop.saveSession({
          ...tabPayload, username: who.username, memberId: who.member_id,
        }) === false) throw Error();
        if (store === current && !sessionLocked) setMacAccountHint({ username: who.username, pin: current.pin });
      } catch {
        rememberSaveFailed = !keychainUnavailable;
        keychainUnavailable = true;
      }
      if (store !== current) return;
    }
  } else {
    try {
      sessionStorage.setItem(sessionKey, JSON.stringify(tabPayload));
    } catch {}
    if (!current.view && !sessionLocked) window.__noiseDesktop?.saveSession?.(tabPayload).catch(() => {});
    if (sessionMeta?.expiresAt != null && !sessionLocked) scheduleSessionExpiry(current, sessionMeta.expiresAt);
  }
  if (sessionLocked) {
    renderFeed().catch(() => {});
    return;
  }
  // The channels this page opens are remembered (sync order, backfill).
  current.trackOpened();
  settings.startAlerts();
  // Reopened offline (the host unreachable at start, rc.3 FUNC-01): what
  // this device keeps, with the offline banner, until the host answers.
  syncOfflineBanner();
  status(current.offlineView ? '' : 'Loading channels…');
  await refreshExtras(current);
  await refresh();
  if (store === current && !sessionLocked && !current.view && isMacApp()) {
    // Let queued notification clicks resolve only after loading channels.
    reportMacSignedIn(current, who);
    window.dispatchEvent(new Event('noise:mac-signed-in'));
  }
  const saveFailedNotice = rememberSaveFailed
    ? (isMacApp() ? 'Couldn’t save your sign-in in Keychain. Sign in again next launch.' : 'Couldn’t remember this browser. You’ll need to sign in next time.')
    : guestSaveFailed ? 'Couldn’t save your guest sign-in ' + thisDevice() + '. Set a password or rejoin next time.' : '';
  if (store === current && !sessionLocked && !current.offlineView) {
    startEventLoop(current);
    mgmt?.loadPendingVoiceInvites?.();
    if (place && channel?.channel_id === place.channel) {
      await restoreFeedPlace(place);
      if (store !== current || sessionLocked || channel?.channel_id !== place.channel) return;
      $('message').setSelectionRange(...place.caret);
      if (document.body.dataset.layout !== 'phone') $('message').focus({ preventScroll: true });
    }
    const resumedNotice = endedMedia ? sessionLockCopy(endedMedia).resumedStatus : '';
    if (saveFailedNotice) {
      status(saveFailedNotice, { kept: true });
    } else if (resumedNotice && store === current && !sessionLocked) {
      status(resumedNotice, { kept: true });
    }
  } else if (saveFailedNotice && store === current && !sessionLocked) {
    status(saveFailedNotice, { kept: true });
  }
}
// What whoami says of this member and the host: at start, and again when a
// page reopened offline reaches the host (its start used the saved answer).
function applyWho(current, who) {
  if (settings?.me && settings.me !== who) Object.assign(settings.me, who);
  $('user-name').textContent = who.display_name;
  $('invite-friend').hidden = !who.username && who.rank !== 'owner';
  $('side-invite').hidden = $('head-invite').hidden = $('invite-friend').hidden;
  if (mgmt) applyInviteScope();
  serverInfo = { version: typeof who.server_version === 'string' ? who.server_version : '' };
  if (store && channelSupportsChat(channel)) renderFeed().catch(() => {});
  applyServerProfile(current, who.server);
  $('create-account').hidden = !!who.username;
}
// The offline banner (rc.3 FUNC-01): shown while the store was opened
// without the host. Retry (and coming back online, and every 20 s) asks the
// host again; once it answers, the page refreshes and listens as usual.
let offlineRetry = 0, offlineTrying = null;
function syncOfflineBanner() {
  // A locked session asks nothing more of the host (enterLock).
  const on = !!store?.offlineView && !sessionLocked;
  $('offline-banner').hidden = !on;
  clearInterval(offlineRetry);
  offlineRetry = on ? setInterval(() => tryOnline(false), 20_000) : 0;
}
function tryOnline(asked = true) {
  const current = store;
  if (!current?.offlineView || sessionLocked) return Promise.resolve();
  if (offlineTrying) return offlineTrying;
  if (asked) { $('offline-banner-retry').disabled = true; $('offline-banner-text').textContent = 'Connecting…'; }
  offlineTrying = current.goOnline().then(async (who) => {
    if (current !== store) return;
    syncOfflineBanner();
    status('');
    // The host's answer now, not the one saved for the offline start (the
    // name, rank, features, version), and what failed offline (custom
    // emoji, soundboard clips). Then, as at start, this page takes the
    // session over (its start-up refresh could not, offline).
    if (who && typeof who === 'object') applyWho(current, who);
    if (!sessionLocked) settings.startAlerts();
    await refreshExtras(current);
    if (current !== store) return;
    await refresh();
    if (store === current && !sessionLocked) {
      startEventLoop(current);
      mgmt?.loadPendingVoiceInvites?.();
    }
  }, (e) => {
    if (current !== store) return;
    // The host answered and refused this session (or it was revoked on this
    // device, or the token is someone else's now): not "unreachable".
    if (e?.message === 'identity changed') {
      const retired = retireChangedPin(current);
      loginScreen('Sign in again to read your channels on this device.');
      return retired;
    }
    if (e instanceof Error && ['unauthenticated', 'member_removed', 'session revoked'].includes(e.message)) { handleError(e, current); return; }
    if (asked) status(unreachable(e) ? 'The server is still unreachable.' : errorMessage(e));
  }).finally(() => {
    offlineTrying = null;
    $('offline-banner-retry').disabled = false;
    $('offline-banner-text').textContent = OFFLINE_TEXT;
  });
  return offlineTrying;
}
const OFFLINE_TEXT = 'You’re offline. Showing messages saved on this device.';
$('offline-banner-retry').onclick = () => tryOnline(true);
window.addEventListener('online', () => {
  if (store && !sessionLocked) settings?.startAlerts();
  tryOnline(false);
});
let joining = false;
let forgotPending = null;
let forgotLock = null;
const lockCurrent = locked => locked && store === locked && sessionLocked && $('reauth').open && forgotLock === locked;
function setForgotMode(mode) {
  const redeem = mode === 'redeem';
  $('forgot-recover-fields').hidden = $('forgot-recover-fields').disabled = redeem;
  $('forgot-redeem-fields').hidden = $('forgot-redeem-fields').disabled = !redeem;
  $('forgot-status').textContent = '';
}
function resetForgotForm() {
  forgotPending = null;
  if (forgotLock) {
    forgotLock = null;
    $('entry').append($('forgot-form'));
    $('reauth-form').hidden = false;
    $('reauth').setAttribute('aria-labelledby', 'reauth-title');
    $('reauth').setAttribute('aria-describedby', 'reauth-note');
    $('forgot-username').readOnly = false;
    $('forgot-redeem-username').parentElement.hidden = false;
    $('forgot-title').textContent = 'Reset your password';
  }
  $('forgot-form').hidden = true;
  $('login').hidden = false;
  $('forgot-form').reset();
  $('forgot-new-recovery').value = '';
  $('forgot-done').hidden = true;
  $('forgot-actions').append($('forgot-back'));
  $('forgot-actions').hidden = false;
  $('forgot-mode').hidden = false;
  $('forgot-password-fields').hidden = $('forgot-password-fields').disabled = false;
  $('forgot-submit').disabled = $('forgot-back').disabled = $('forgot-continue').disabled = false;
  setForgotMode('recover');
}
function entryMode(guest) {
  joining = guest;
  const identity = !guest && invitePage.identity;
  authServer('entry', identity?.name);
  $('forgot-host').textContent = location.host;
  $('forgot-form').hidden = true;
  $('login').hidden = false;
  $('account-fields').disabled = $('account-fields').hidden = guest;
  $('guest-fields').disabled = $('guest-fields').hidden = !guest;
  $('forgot-password').hidden = guest;
  $('entry-title').textContent = guest ? 'Join with an invite' : 'Sign in to Noise';
  $('entry-note').hidden = !guest && !identity;
  $('entry-note').textContent = guest
    ? 'Paste the invite link you were sent.'
    : identity ? 'Server key matches this invite.' : '';
  $('saved-retry').hidden = true;
  $('submit-login').textContent = guest ? 'Continue' : 'Sign in';
  $('entry-mode').textContent = guest ? 'Sign in with an account' : invitePage.link ? 'Back to the invite' : 'Join with an invite';
  $('login-status').textContent = entryBlocked;
  syncRememberFields();
}
$('forgot-password').onclick = () => {
  resetForgotForm();
  $('login').hidden = true;
  $('forgot-form').hidden = false;
  $('forgot-username').value = $('username').value.trim();
  ($('forgot-username').value ? $('forgot-recovery-code') : $('forgot-username')).focus();
};
// W102. Use the same receipt and both recovery methods, bound to the
// locked account. The host checks the username against an owner's code too.
$('reauth-forgot').onclick = () => {
  const name = settings?.me?.username;
  if (!name || !sessionLocked || !store || !$('reauth').open) return;
  resetForgotForm();
  forgotLock = store;
  $('reauth-password').value = '';
  $('reauth-form').hidden = true;
  $('reauth').append($('forgot-form'));
  $('reauth').setAttribute('aria-labelledby', 'forgot-title');
  $('reauth').setAttribute('aria-describedby', 'forgot-host forgot-note');
  $('forgot-title').textContent = 'Reset password for ' + name;
  $('forgot-host').textContent = location.host;
  $('forgot-username').value = name;
  $('forgot-username').readOnly = true;
  $('forgot-redeem-username').parentElement.hidden = true;
  $('forgot-form').hidden = false;
  $('forgot-recovery-code').focus();
};
$('forgot-back').onclick = () => {
  const locked = forgotLock;
  if (forgotPending) retireUnusedSession(forgotPending.token, forgotPending.pin);
  resetForgotForm();
  $(locked ? 'reauth-password' : 'username').focus();
};
function inviteKeyChanged(error) {
  if (error?.message !== 'server_identity_changed' || !invitePage.link) return false;
  resetForgotForm();
  $('password').value = '';
  $('entry').hidden = true;
  invitePage.keyChanged();
  return true;
}
$('forgot-mode').onchange = (e) => {
  if (e.target.name === 'forgot-mode') {
    setForgotMode(e.target.value);
    (e.target.value === 'redeem' ? $('forgot-reset-code') : forgotLock ? $('forgot-recovery-code') : $('forgot-username')).focus();
  }
};
$('forgot-copy-recovery').onclick = async () => {
  const code = $('forgot-new-recovery').value;
  if (!code) return;
  try {
    await navigator.clipboard.writeText(code);
    $('forgot-copy-recovery').textContent = 'Copied';
    $('forgot-status').textContent = 'Recovery code copied.';
  } catch {
    $('forgot-new-recovery').select();
    $('forgot-status').textContent = 'Copy the selected recovery code.';
  }
};
$('forgot-continue').onclick = async () => {
  const pending = forgotPending;
  if (!pending || $('forgot-continue').disabled) return;
  const active = () => forgotPending === pending && (!pending.locked || lockCurrent(pending.locked));
  if (!active()) return;
  $('forgot-continue').disabled = true;
  $('forgot-status').textContent = 'Signing in…';
  try {
    await connect(pending.token, pending.pin, pending.attempt, active, null, pending.locked, pending.policy);
    if (active()) resetForgotForm();
  } catch (err) {
    if (!active()) return;
    if (pending.locked) $('forgot-done').append($('forgot-back'));
    $('forgot-status').textContent = errorMessage(err);
    $('forgot-continue').disabled = false;
  }
};
$('forgot-form').onsubmit = async (e) => {
  e.preventDefault();
  const locked = forgotLock;
  if ($('forgot-submit').disabled || forgotPending || (locked && !lockCurrent(locked))) return;
  const username = locked ? settings.me.username : null;
  const mode = $('forgot-form').querySelector('input[name="forgot-mode"]:checked')?.value || 'recover';
  const newPassword = $('forgot-new-password').value;
  const confirmPassword = $('forgot-confirm-password').value;
  if (newPassword.length < 8) {
    $('forgot-status').textContent = 'New password must be at least 8 characters.';
    return;
  }
  if (newPassword !== confirmPassword) {
    $('forgot-status').textContent = 'New passwords do not match.';
    return;
  }
  const command = mode === 'redeem'
    ? {
        op: 'redeem_reset',
        reset_code: $('forgot-reset-code').value.trim(),
        new_password: newPassword,
        ...(username || $('forgot-redeem-username').value.trim() ? { username: username || $('forgot-redeem-username').value.trim() } : {}),
      }
    : {
        op: 'recover',
        username: username || $('forgot-username').value.trim(),
        recovery_code: $('forgot-recovery-code').value.trim(),
        new_password: newPassword,
      };
  $('forgot-submit').disabled = $('forgot-back').disabled = true;
  const attempt = ++sessionAttempt;
  $('forgot-status').textContent = 'Updating password…';
  try {
    const pin = locked?.pin || invitePage.identity?.pin;
    const result = await retryBusy(() => NoiseOffline.request('account', command, { pin }), 3);
    if (attempt !== sessionAttempt || (locked && !lockCurrent(locked))) {
      retireUnusedSession(result.token, pin || result.server_pin);
      return;
    }
    if (locked && result.member_id !== settings.me.member_id) {
      retireUnusedSession(result.token, pin);
      throw Error('This reset doesn’t match your account.');
    }
    $('forgot-new-password').value = $('forgot-confirm-password').value = '';
    $('forgot-recovery-code').value = $('forgot-reset-code').value = '';
    forgotPending = { token: result.token, pin: pin || result.server_pin, attempt, locked, policy: signInPolicy(result, locked ? remembers('reauth-remember') : installedWebApp()) };
    $('forgot-new-recovery').value = result.recovery_code || '';
    $('forgot-copy-recovery').textContent = 'Copy';
    $('forgot-mode').hidden = true;
    $('forgot-recover-fields').hidden = $('forgot-recover-fields').disabled = true;
    $('forgot-redeem-fields').hidden = $('forgot-redeem-fields').disabled = true;
    $('forgot-password-fields').hidden = $('forgot-password-fields').disabled = true;
    $('forgot-actions').hidden = true;
    $('forgot-done').hidden = false;
    $('forgot-status').textContent = '';
    $('forgot-copy-recovery').focus();
  } catch (err) {
    if (attempt !== sessionAttempt || (!locked && inviteKeyChanged(err))) return;
    $('forgot-status').textContent = err?.message === 'invalid_credentials'
      ? (mode === 'redeem' ? 'Reset code is invalid or expired.' : 'Check your username and recovery code.')
      : errorMessage(err);
  } finally {
    $('forgot-submit').disabled = $('forgot-back').disabled = false;
  }
};
$('entry-mode').onclick = () => {
  // From the sign-in form that an invite page opened: back to that invite.
  if (!joining && invitePage.link) {
    $('entry').hidden = true;
    invitePage.resume();
    return;
  }
  entryMode(!joining);
  $(joining ? 'invite-link' : 'username').focus();
};
// The invite page (invite-page.mjs). Its "Sign in to …" link opens the
// account form; "Back to the invite" returns.
const invitePage = createInvitePage({
  join: joinFromInvite,
  replace() {
    invitePage.replaceLink();
    setPendingRoom(null);
    entryMode(true);
    $('entry').hidden = false;
    $('invite-link').focus();
  },
  signIn(room) {
    setPendingRoom(room, true);
    invitePage.hide();
    entryMode(false);
    $('entry').hidden = false;
    $('username').focus();
  },
  shown() { $('entry').hidden = true; },
});
function showInvite(link) {
  setPendingRoom(null);
  $('invite-link').value = '';
  entryMode(false);
  return invitePage.show(link);
}
if (window.NoiseShell) window.NoiseShell.showInvite = showInvite;
// First arrival (mockup `invite`, note `first`): the guest lands in the
// first text channel with "Say hi to #…" in an empty composer, no call and no
// microphone. The chosen avatar is saved.
// sayHi: the channel that says "Say hi", or 'next' until the first channel
// after joining is chosen (a refresh already running may choose it later).
let sayHi = null;
function composerPlaceholder() {
  const next = channel;
  if (sayHi === 'next' && next) {
    sayHi = next.kind === 'text' && !next.isDm ? next.channel_id : null;
    $('message').value = '';
    $('message').focus({ preventScroll: true });
  }
  $('message').placeholder = !next ? 'Write a message'
    : sendBlocked(next) ? sendBlocked(next)
    : next.isDm ? 'Message @' + next.name
    : sayHi === next.channel_id ? 'Say hi to #' + next.name
    : (next.kind === 'voice' ? 'Message ' : 'Message #') + next.name;
  $('message').setAttribute('aria-label', $('message').placeholder);
}
const DESKTOP_HINT_KEY = 'noise.web.desktopHint.v1';
function offerDesktopApp() {
  // Not inside the Windows app, not on phones or tablets, and only once.
  if (window.__noiseDesktop || document.body.dataset.layout === 'phone' || !isWindowsBrowser() || matchMedia('(pointer: coarse)').matches) return;
  try {
    if (localStorage.getItem(DESKTOP_HINT_KEY)) return;
    localStorage.setItem(DESKTOP_HINT_KEY, 'shown');
  } catch { return; }
  $('desktop-hint').hidden = false;
  windowsDownload().then((d) => {
    const link = $('desktop-hint-get');
    link.href = d.href;
    if (d.local) link.setAttribute('download', '');
  });
}
$('desktop-hint-close').onclick = () => {
  $('desktop-hint').hidden = true;
  $('message').focus();
};
async function joinFromInvite({ link, name, avatar, isCurrent }) {
  const attempt = ++sessionAttempt;
  let joined;
  try {
    // Redemption is keyed by a stored join secret, so a retry is the same join.
    joined = await retryBusy(() => redeemInvite(link, name), CONNECT_RETRIES);
  } catch (e) {
    e.friendly = e?.name === 'TypeError' || e?.name === 'TimeoutError'
      ? location.host + ' didn’t answer. Check your connection and try again.'
      : errorMessage(e);
    throw e;
  }
  // A reply for an attempt given up on (a password sign-in since, or
  // another invite) changes nothing: in particular it opens no room for
  // whoever is signed in now.
  if (attempt !== sessionAttempt || !isCurrent()) return;
  // A room invite (WP7) opens its room once joined, for this attempt only.
  let room = null;
  try { room = inviteParts(link).room ?? null; } catch {}
  setPendingRoom(room, true);
  const forget = () => { if (room != null && pendingRoom === room) setPendingRoom(null); };
  try {
    await connect(joined.token, joined.pin, attempt, isCurrent, joined, null, { remember: 'clear' });
  } catch (e) {
    if (attempt !== sessionAttempt || !isCurrent()) { forget(); return; }
    await rememberJoinedGuest(joined);
    // The membership is saved in this browser: Join again (or a reload)
    // only opens it.
    e.friendly = isBusy(e)
      ? 'You joined, but ' + location.host + ' is busy. Press Join again in a moment.'
      : 'You joined, but the page couldn’t open: ' + errorMessage(e) + ' Press Join again to open it.';
    throw e;
  }
  const current = store;
  if (attempt !== sessionAttempt || current?.token !== joined.token) { forget(); return; }
  sayHi = 'next';
  composerPlaceholder();
  try {
    const picture = await avatar();
    if (picture && store === current) {
      await retryBusy(() => saveProfile((fields) => current.host('account', { op: 'set_profile', ...fields }), {}, picture));
      if (store === current) refresh();
    }
  } catch {
    if (store === current) status('Your avatar couldn’t be saved. Choose it again in Settings.');
  }
}
$('removed-ok').onclick = () => {
  const kicked = $('removed-screen').dataset.action === 'kicked';
  $('removed-screen').hidden = true;
  entryMode(kicked);
  $(joining ? 'invite-link' : 'username')?.focus();
};
$('login').addEventListener('input', () => { $('saved-retry').hidden = true; });
$('login').onsubmit = async (e) => {
  e.preventDefault();
  if ($('submit-login').disabled) return;
  if (joining) {
    // A pasted link opens the invite page, which checks it with the host.
    try {
      const url = serverDestination($('invite-link').value, location, true);
      if (url.origin === location.origin) return showInvite(url.href);
      // The token stays in the destination's fragment. Never preview on
      // the current server or store the invite with saved shortcuts.
      if (isMacApp()) await window.noiseMac.request('openServer', { url: url.href });
      else if (window.__noiseDesktop) await window.__noiseDesktop.openServer(url.href);
      else window.open(url.href, '_blank', 'noopener,noreferrer');
      $('invite-link').value = '';
    } catch (err) {
      $('login-status').textContent = errorMessage(err);
      return;
    }
    return;
  }
  const remember = remembers('login-remember');
  let timedOut = false;
  $('saved-retry').hidden = true;
  $('submit-login').textContent = 'Sign in';
  $('entry-server').disabled = $('forgot-password').disabled = $('entry-mode').disabled = $('submit-login').disabled = $('login-remember').disabled = true;
  const attempt = ++sessionAttempt;
  $('login-status').textContent = 'Signing in…';
  try {
    const pin = invitePage.identity?.pin || (keychainUnavailable && $('username').readOnly ? macAccountHint()?.pin : undefined);
    const signedIn = await passwordSignIn($('username').value.trim(), $('password').value, pin, { remember });
    if (attempt !== sessionAttempt) {
      retireUnusedSession(signedIn.token, pin || signedIn.server_pin);
      return;
    }
    await connect(signedIn.token, pin || signedIn.server_pin, attempt, () => true, null, null, signInPolicy(signedIn, remember));
  } catch (err) {
    if (attempt !== sessionAttempt || inviteKeyChanged(err)) return;
    timedOut = err.name === 'TimeoutError';
    $('login-status').textContent = signInError(err);
    $('password').focus();
    $('password').select();
  } finally {
    $('entry-server').disabled = $('forgot-password').disabled = $('entry-mode').disabled = $('submit-login').disabled = false;
    syncRememberFields();
    if (timedOut) $('submit-login').textContent = 'Try again';
  }
};
// Invite a friend to the server, or to one voice room (header and filmstrip
// invite): the room's link opens that room after joining.
let inviteRoom = null;
// design: mic. An address can only show the room. Joining it, which may turn on
// a microphone, takes a press of Join or Sign in on the invite page.
let pendingRoom = null, pendingJoin = false;
function setPendingRoom(room, join = false) {
  pendingRoom = room ?? null;
  pendingJoin = room != null && join;
}
function openInvite(room = null) {
  const name = room != null && media?.rooms.get(room)?.name;
  inviteRoom = name ? room : null;
  $('invite-heading').textContent = name ? 'Invite to ' + name : 'Invite a friend';
  $('invite-friend').onclick.call(null, true);
}
$('invite-friend').onclick = (keep) => {
  if (keep !== true) { inviteRoom = null; $('invite-heading').textContent = 'Invite a friend'; }
  const now = Date.now();
  const localMinute = (ms) => new Date(ms - new Date(ms).getTimezoneOffset() * 60000).toISOString().slice(0, 16);
  $('invite-expiry').max = localMinute(now + 365 * 86400000);
  $('invite-expiry').value = localMinute(now + 86400000);
  $('invite-uses').value = '1';
  inviteRevision++;
  $('invite-advanced').open = false;
  $('make-invite').disabled = $('invite-expiry').disabled = $('invite-uses').disabled = false;
  resetInviteLink();
  $('invite-editor').showModal();
};
$('close-invite').onclick = () => $('invite-editor').close();
$('create-account').onclick = () => {
  // W241: what a guest is, said where a password is offered.
  $('account-purpose').textContent = 'As a guest you belong to ' + thisDevice().replace(/^(in|on) /, '') +
    '. Set a password to sign in on other devices.';
  $('account-form').reset();
  $('account-form').hidden = $('account-submit').hidden = false;
  $('recovery-field').hidden = $('copy-recovery').hidden = true;
  $('copy-recovery').textContent = 'Copy code';
  $('account-status').textContent = '';
  $('account-editor').showModal();
};
$('account-close').onclick = () => $('account-editor').close();
$('copy-recovery').onclick = async () => {
  try {
    await navigator.clipboard.writeText($('recovery-code').value);
    $('copy-recovery').textContent = 'Copied';
    $('account-status').textContent = 'Recovery code copied. Store it somewhere safe.';
  } catch {
    $('recovery-code').select();
    $('account-status').textContent = 'Copy the selected recovery code.';
  }
};
$('account-editor').addEventListener('cancel', (e) => {
  if ($('account-submit').disabled) e.preventDefault();
});
$('account-editor').addEventListener('close', () => {
  $('account-password').value = $('recovery-code').value = '';
});
async function upgradeMacGuest(current, credential) {
  const { token, pin, memberId, username } = credential;
  const sameMember = () => store === current && !sessionLocked && current.token === token &&
    current.pin === pin && settings?.me?.member_id === memberId;
  if (!sameMember()) return;
  // The host has confirmed the account. Its old guest entry is no longer
  // a fallback, even if the native save is unavailable on this launch.
  forgetGuest(token).catch(() => {});
  const deadline = Date.now() + REMEMBER_SESSION_MS;
  scheduleSessionExpiry(current, deadline);
  try {
    const saved = await window.noiseMac.request('upgradeGuest', { token, pin, username, memberId });
    if (!sameMember()) return;
    if (!Number.isFinite(saved?.expiresAt)) throw Error();
    scheduleSessionExpiry(current, Math.min(saved.expiresAt, deadline));
    if (!sameMember()) return;
    if (saved.kept === true) {
      keychainUnavailable = false;
      setMacAccountHint({ username, pin });
      return;
    }
  } catch { /* The account and recovery code still work. */ }
  if (!sameMember()) return;
  keychainUnavailable = true;
  const notice = 'Couldn’t save your sign-in in Keychain. Sign in again next launch.';
  if ($('account-editor').open) $('account-status').textContent = notice;
  else status(notice, { kept:true });
}
$('account-form').onsubmit = async (e) => {
  e.preventDefault();
  const current = store;
  const memberId = settings?.me?.member_id;
  const guest = isMacApp() && window.noiseMac.features?.includes('upgradeGuest') &&
    !settings?.me?.username && Number.isSafeInteger(memberId) && memberId > 0
    ? { token:current.token, pin:current.pin, memberId } : null;
  $('account-close').disabled = $('account-submit').disabled = true;
  try {
    const result = await current.host('account', {
      op: 'upgrade',
      username: $('account-username').value.trim(),
      password: $('account-password').value,
    });
    if (store !== current || sessionLocked || !$('account-editor').open) return;
    $('account-password').value = '';
    $('account-form').hidden = $('account-submit').hidden = true;
    $('account-status').textContent = 'Your account is ready. Store this code before closing.';
    $('recovery-code').value = result.recovery_code;
    $('recovery-field').hidden = $('copy-recovery').hidden = false;
    $('create-account').hidden = true;
    if (guest && result.member_id === memberId && result.username) {
      // The code is already visible. Never block copying or closing it on Keychain.
      void upgradeMacGuest(current, { ...guest, username:result.username });
    }
    if (settings?.me) {
      settings.me.username = result.username || $('account-username').value.trim();
      settings.me.account = true;
      settings.refreshScope();
      // Invite buttons follow what this member may do, not the new account alone.
      applyInviteScope();
    }
  } catch (e) {
    $('account-status').textContent = errorMessage(e);
  } finally {
    $('account-close').disabled = $('account-submit').disabled = false;
  }
};
let inviteRevision = 0;
function resetInviteLink() {
  const count = $('invite-uses').value;
  const end = new Date($('invite-expiry').value);
  const uses = count ? count + (Number(count) === 1 ? ' use' : ' uses') : 'Unlimited uses';
  const date = Number.isFinite(end.getTime()) ? end.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' }) : '—';
  $('invite-limits').textContent = uses + ' · Expires ' + date;
  $('share-link').value = $('invite-status').textContent = '';
  $('share-link-field').hidden = $('copy-invite').hidden = true;
  $('make-invite').hidden = $('copy-invite').disabled = false;
}
$('invite-advanced').oninput = resetInviteLink;
$('invite-form').addEventListener('invalid', () => { $('invite-advanced').open = true; }, true);
$('invite-editor').addEventListener('close', () => {
  if ($('invite-editor').open) return;
  inviteRevision++;
  $('share-link').value = '';
});
async function copyInvite() {
  const link = $('share-link').value;
  if (!link || $('copy-invite').disabled) return;
  const active = () => $('invite-editor').open && $('share-link').value === link;
  $('copy-invite').disabled = true;
  try {
    await navigator.clipboard.writeText(link);
    if (!active()) return;
    interactionCue('copy');
    $('copy-invite').textContent = 'Copy again';
    $('invite-status').textContent = 'Link copied.';
    $('copy-invite').disabled = false;
    if (document.activeElement === document.body) $('copy-invite').focus();
  } catch {
    if (!active()) return;
    $('share-link').focus();
    $('share-link').select();
    $('invite-status').textContent = 'Copy the selected link.';
  } finally {
    if (active()) $('copy-invite').disabled = false;
  }
}
$('copy-invite').onclick = copyInvite;
$('invite-form').onsubmit = async (e) => {
  e.preventDefault();
  const current = store;
  if (!current || sessionLocked || $('make-invite').disabled || $('make-invite').hidden) return;
  const revision = inviteRevision;
  const active = () => revision === inviteRevision && store === current && !sessionLocked && $('invite-editor').open;
  if ($('invite-friend').hidden || (inviteRoom != null && !media?.rooms.has(inviteRoom))) {
    $('invite-status').textContent = 'This invite is no longer available.';
    $('make-invite').disabled = true;
    return;
  }
  $('make-invite').disabled = $('invite-expiry').disabled = $('invite-uses').disabled = true;
  $('invite-status').textContent = 'Creating link…';
  try {
    const link = await makeInvite(current, $('invite-expiry').value, $('invite-uses').value, inviteRoom);
    if (!active()) return;
    $('share-link').value = link;
    $('share-link-field').hidden = $('copy-invite').hidden = $('copy-invite').disabled = false;
    $('make-invite').hidden = true;
    $('copy-invite').textContent = 'Copy link';
    await copyInvite();
  } catch (e) {
    if (!active()) return;
    $('invite-advanced').open = true;
    $('invite-status').textContent = errorMessage(e);
  } finally {
    if (active()) $('make-invite').disabled = $('invite-expiry').disabled = $('invite-uses').disabled = false;
  }
};
// Compression is opt-in. The outbox sees only the file the sender approves.
// Keep one encoder at a time and cancel it when leaving the conversation.
function cancelCompression() {
  const job = clipJob;
  clipJob = null;
  job?.controller.abort();
}
// Channel drafts use numeric IDs. Thread drafts use the same per-profile,
// per-channel and per-root key as their text.
function removeQueuedFiles(id, sent) {
  const remaining = fileDrafts.get(id)?.filter(f => !sent.includes(f));
  if (remaining?.length) fileDrafts.set(id, remaining);
  else fileDrafts.delete(id);
}
function swapDraft(id, before, after) {
  fileDrafts.set(id, fileDrafts.get(id).map(f => f === before ? after : f));
}
async function prepareClip(file, id, limit) {
  if (clipJob || sendOp || threadSending || sessionLocked ||
      (channel?.channel_id !== id && (threadView.root == null || id !== threadKey()))) return;
  const job = clipJob = { file, id, controller: new AbortController(), percent: 0 };
  drawDraftFiles();
  try {
    const result = await compressClip(file, limit, job.controller.signal, percent => {
      if (clipJob !== job || job.percent === percent) return;
      job.percent = percent;
      job.label.textContent = 'Compressing ' + percent + '%';
    });
    if (clipJob !== job) return;
    if (result.file) {
      compressedOriginals.set(result.file, file);
      swapDraft(id, file, result.file);
    } else compressionNotes.set(file, result.reason);
  } catch {
    if (clipJob === job) compressionNotes.set(file, 'Compression failed · original kept');
  } finally {
    if (clipJob === job) {
      clipJob = null;
      drawDraftFiles();
    }
  }
}
function draftRow(file, id, thread) {
  const row = (thread ? threadDraftFiles : draftFiles).row(file, {
    pending: true,
    remove: () => {
      if (file === clipJob?.file) cancelCompression();
      const position = fileDrafts.get(id).indexOf(file);
      fileDrafts.set(id, fileDrafts.get(id).filter(f => f !== file));
      drawDraftFiles();
      const remaining = $(thread ? 'thread-draft-files' : 'draft-files').querySelectorAll('.attachment-meta button');
      (remaining[Math.min(position, remaining.length - 1)] || $(thread ? 'thread-message' : 'message')).focus({ preventScroll: true });
      remaining[Math.min(position, remaining.length - 1)]?.scrollIntoView({ block: 'nearest' });
    },
  });
  if (!row.querySelector('img')) row.prepend(svgUse('file', 's'));
  const limit = attachmentPolicy.get(channel?.channel_id)?.bytes;
  const original = compressedOriginals.get(file);
  if (!original && !canCompress(file, limit)) return row;
  const tools = element('div', '', 'clip-tools');
  const label = element('span', '');
  label.setAttribute('role', 'status');
  const button = element('button', '');
  button.type = 'button';
  if (original) {
    label.textContent = 'Saved ' + fileSize(original.size - file.size);
    button.textContent = 'Undo';
    button.onclick = () => {
      if (sendOp || threadSending) return;
      swapDraft(id, file, original);
      drawDraftFiles();
    };
  } else if (clipJob?.file === file) {
    clipJob.label = label;
    label.textContent = 'Compressing ' + clipJob.percent + '%';
    button.textContent = 'Cancel';
    button.onclick = () => { cancelCompression(); drawDraftFiles(); };
  } else {
    label.textContent = compressionNotes.get(file) || 'On this device';
    if (file.size > limit) label.textContent += ' · Over ' + fileSize(limit) + ' limit';
    button.textContent = 'Compress video';
    button.disabled = !!clipJob;
    button.onclick = () => prepareClip(file, id, limit);
  }
  tools.append(label, button);
  row.append(tools);
  return row;
}
function drawDraftFiles() {
  draftViewport.disconnect();
  draftFiles.clear();
  threadDraftFiles.clear();
  drawFileTray($('draft-files'), channel?.channel_id, false);
  drawFileTray($('thread-draft-files'), threadView.root == null ? null : threadKey(), true);
  syncSend();
  syncThreadSend();
}
function drawFileTray(tray, id, thread) {
  const files = sessionLocked ? [] : fileDrafts.get(id) || [];
  const top = tray.querySelector('.draft-rows')?.scrollTop || 0;
  tray.replaceChildren();
  if (files.length) {
    const list = element('div', '', 'draft-rows');
    list.append(...files.map(file => draftRow(file, id, thread)));
    if (files.length > 1) {
      const count = element('small', files.length + ' files', 'draft-count');
      tray.append(count);
      list.onscroll = updateFileRange;
      draftViewport.observe(list);
    }
    tray.append(list);
    list.scrollTop = top;
    updateFileRange();
  }
}
function updateFileRange() {
  for (const id of ['draft-files', 'thread-draft-files']) updateTrayRange($(id).querySelector('.draft-rows'));
}
function updateTrayRange(list) {
  if (!list) return;
  list.toggleAttribute('data-short', currentLayout() === 'phone' && (window.visualViewport?.height ?? innerHeight) < 420);
  const count = list.previousElementSibling;
  if (!count) return;
  const rows = [...list.children], box = list.getBoundingClientRect();
  const visible = rows.filter(row => {
    const r = row.getBoundingClientRect();
    return r.bottom > box.top && r.top < box.bottom;
  });
  const first = rows.indexOf(visible[0]) + 1, last = rows.indexOf(visible.at(-1)) + 1;
  const range = visible.length && visible.length < rows.length ? (first === last ? first : first + '–' + last) + ' of ' : '';
  count.textContent = range + rows.length + ' files';
}
const draftViewport = new ResizeObserver(updateFileRange);
window.visualViewport?.addEventListener('resize', updateFileRange);
function filesBlocked(files, id = channel?.channel_id) {
  const limit = attachmentPolicy.get(channel?.channel_id)?.bytes;
  return (clipJob && clipJob.id === id) || files.some(file => !limit || file.size > limit);
}
function addFiles(selectedFiles, thread = false) {
  if (sessionLocked || !channelSupportsChat(channel) || $(thread ? 'thread-attach' : 'attach').disabled) return;
  if (thread && (threadView.root == null || threadView.channel !== channel.channel_id)) return;
  const key = thread ? threadKey() : channel.channel_id;
  const policy = attachmentPolicy.get(channel.channel_id);
  if (!policy) { status('Attachments aren’t available here.'); return; }
  const files = [...(fileDrafts.get(key) || []), ...selectedFiles];
  const oversized = files.find((f) => f.size > policy.bytes && !canCompress(f, policy.bytes));
  if (oversized) { status(oversized.name + ' exceeds the ' + fileSize(policy.bytes) + ' per-file limit.'); return; }
  if (files.some((f) => !f.size)) { status('Empty files can’t be attached.'); return; }
  if (files.length > policy.count) { status('Choose up to ' + policy.count + ' attachments per message.'); return; }
  fileDrafts.set(key, files);
  drawDraftFiles();
  // Fine pointers send a reply with Enter. Keep the picker from reopening.
  if (thread && !coarsePointer.matches) $('thread-message').focus({ preventScroll: true });
}
function bindAttachments(thread) {
  const id = thread ? 'thread-attach' : 'attach';
  const picker = $(id + '-files');
  const target = () => thread ? threadKey() : channel?.channel_id;
  let pending;
  $(id).onclick = () => {
    if (!store || sessionLocked || !attachmentPolicy.has(channel?.channel_id)) {
      status('Attachments aren’t available here.');
      return;
    }
    pending = { store, key: target() };
    picker.click();
  };
  picker.oncancel = () => { pending = null; };
  picker.onchange = () => {
    if (!pending || (pending.store === store && pending.key === target())) addFiles(picker.files, thread);
    pending = null;
    picker.value = '';
  };
  $(thread ? 'thread-message' : 'message').onpaste = e => {
    if (e.clipboardData?.files.length) {
      e.preventDefault();
      addFiles(e.clipboardData.files, thread);
    }
  };
  const drop = thread ? $('thread-pane') : document.querySelector('.conversation');
  drop.ondragover = e => { if (e.dataTransfer.types.includes('Files')) e.preventDefault(); };
  drop.ondrop = e => {
    if (e.dataTransfer.files.length) {
      e.preventDefault();
      e.stopPropagation();
      addFiles(e.dataTransfer.files, thread);
    }
  };
}
bindAttachments(false);
bindAttachments(true);
// Send lights up only when there is something to send.
function syncSend() {
  const input = $('message');
  const files = fileDrafts.get(channel?.channel_id) || [];
  const hasContent = !!input.value.trim() || !!files.length;
  const send = $('send');
  send.disabled = input.disabled || !!sendOp || slashRunning || !hasContent || filesBlocked(files);
  send.classList.toggle('is-ready', !send.disabled);
}

// ------------------------------------------------------------ slash commands
// Typing "/" at the start opens the list; arrows move between the commands
// that can run, Enter or Tab completes, Esc closes. Commands that need a
// later work package stay listed but disabled, with the reason, and are
// skipped. The composer is a textbox with list autocomplete (aria-autocomplete,
// aria-controls, aria-activedescendant): a textarea cannot take the combobox
// role, so it carries no aria-expanded either.
const slash = { items: [], at: -1 };
// Per channel: the draft the command palette set aside, and a revision bumped by
// every change to that channel's composer text (not by switching channels),
// so a command that finishes later clears only the invocation it ran from.
const slashSaved = new Map();
// Channels whose composer holds a submitted command (refused, or still
// running): their set-aside draft is not put back by leaving the channel.
const slashSubmitted = new Set();
const draftRevisions = new Map();
const draftRev = (id = channel?.channel_id) => draftRevisions.get(id) ?? 0;
function bumpDraft(id = channel?.channel_id) { draftRevisions.set(id, draftRev(id) + 1); }
// Each composer with commands and mentions (the channel's, which is a
// voice room's too, and the thread pane's reply box, owner feedback rc.4):
// its field, lists and state; `changed` after the list wrote into the
// field, `submit` to send it, `blocked` what can't run from it.
function slashOpen(c = mainComp) { return !c.slashPop().hidden; }
// Why a command can't run from here right now, or null (owner feedback 1:
// the voice commands work from any channel, on the current call; without
// one they are listed greyed, saying why). runSlash still checks the real
// outcome when one is sent anyway.
function shareTarget() {
  const call = media?.call;
  const id = call?.channel ?? (channel?.kind === 'voice' ? channel.channel_id : lastVoiceRoom);
  const target = settings?.channels?.find(c => c.kind === 'voice' && c.channel_id === id && c.accessible);
  if (!target || sessionLocked) return { reason: 'Open a voice room first' };
  if (call && !call.connected) return { reason: 'Wait for the call to connect' };
  if (mgmt?.state.loaded && !mgmt.canIn(id, 'stream')) return { reason: 'You can’t go live in this room' };
  const control = call ? callAction('share-voice-screen') : share?.rooms.get(id)?.control;
  if (!share || !control || control.hidden) return { reason: 'This browser can’t share a screen' };
  if (share.blocked?.(id, { quiet: true })) return { reason: 'Share in your call’s channel or leave the call first' };
  if (control.disabled && share.active?.channel !== id)
    return { reason: share.active ? 'Stop your other stream first' : 'Screen sharing is unavailable' };
  return { id, name: target.name, control };
}
function slashBlocked(c) {
  if (c.needs) return c.needs;
  const call = media?.call;
  switch (c.action) {
    case 'golive': return shareTarget().reason || null;
    case 'leave': return call ? null : 'You are not in a call';
    case 'mute': return !call?.connected ? 'Join a voice room first' : !call.listening && media.serverMuted?.() ? 'Muted by a moderator' : null;
    case 'deafen': return call?.connected ? null : 'Join a voice room first';
    case 'sound': return call?.connected ? null : 'Join a voice room to play sounds';
    case 'stats': return connectionDetails.unavailable() || null;
    case 'watch': return [...(media?.rooms?.values() || [])].some((room) => (room.tracks || []).some((t) => t.kind === 'video' && t.rendition_of == null && t.member_id !== settings?.me?.member_id)) ? null : 'No one is live right now';
    case 'join': return (settings?.channels || []).some((r) => r.kind === 'voice') ? null : 'This server has no voice rooms';
    default: return null;
  }
}
const slashEnabled = (i, c = mainComp) => !!c.slash.items[i] && !c.slash.items[i].needs;
function closeSlash(c = mainComp) {
  c.slashPop().hidden = true;
  c.input().removeAttribute('aria-activedescendant');
  c.slash.items = [];
}
function leaveComposer(comp) {
  setTimeout(() => {
    const input = comp.input();
    if (document.activeElement === input) return;
    closeMention(comp);
    if (!slashOpen(comp) || comp.slashPop().contains(document.activeElement)) return;
    closeSlash(comp);
    if (/^\/[a-z]*$/i.test(input.value)) {
      if (comp === threadComp) restoreThreadDraft();
      else restoreSlashDraft();
    }
  }, 0);
}
// Commands sets the draft aside. It comes back when the list closes
// without a command, or after the command ran.
function restoreSlashDraft(channelId = channel?.channel_id) {
  slashSubmitted.delete(channelId);
  if (!slashSaved.has(channelId)) return false;
  const value = slashSaved.get(channelId);
  slashSaved.delete(channelId);
  if (channel?.channel_id === channelId) {
    const input = $('message');
    input.value = value;
    input.setSelectionRange(input.value.length, input.value.length);
    bumpDraft(channelId);
    syncSend();
  } else drafts.set(channelId, value);
  return true;
}
function moveSlash(step, comp = mainComp) {
  const slash = comp.slash, n = slash.items.length;
  for (let k = 1; k <= n; k++) {
    const i = (((slash.at + step * k) % n) + n) % n;
    if (slashEnabled(i, comp)) { slash.at = i; return; }
  }
}
function drawSlash(comp = mainComp) {
  const input = comp.input(), slash = comp.slash;
  const items = input.disabled ? [] : slashMatches(input.value).map((c) => ({ ...c,
    desc: c.action === 'mute' && media?.call?.listening ? 'Turn on your mic' : c.desc, needs: comp.blocked?.(c) || slashBlocked(c) }));
  slash.items = items;
  if (!items.length) { closeSlash(comp); return; }
  if (!slashEnabled(slash.at, comp)) slash.at = items.findIndex((c) => !c.needs);
  const pop = comp.slashPop();
  const head = element('div', 'Commands', 'slash-head');
  head.setAttribute('aria-hidden', 'true');
  const rows = items.map((c, i) => {
    const row = element('div', '', 'pr' + (i === slash.at ? ' on' : '') + (c.needs ? ' is-off' : ''));
    row.id = comp.optPrefix + 'slash-opt-' + c.name;
    row.setAttribute('role', 'option');
    row.setAttribute('aria-selected', String(i === slash.at));
    if (c.needs) row.setAttribute('aria-disabled', 'true');
    const name = element('b', '/' + c.name);
    if (c.args) name.append(element('span', ' ' + c.args, 'slash-args'));
    row.append(name, element('span', c.needs ? c.desc + ' · ' + c.needs : c.desc, 'slash-desc'));
    row.onpointerdown = (e) => e.preventDefault();
    row.onclick = () => {
      if (c.needs) { status('/' + c.name + ': ' + c.needs + '.'); return; }
      input.focus({ preventScroll: true });
      slash.at = i;
      completeSlash(true, comp);
    };
    return row;
  });
  // Where /spoiler is listed, the two ways to write one by hand.
  const spoilerRow = rows[items.findIndex((c) => c.name === 'spoiler')];
  const foot = spoilerRow ? slashSpoilerHelp(comp) : null;
  if (spoilerRow) spoilerRow.setAttribute('aria-description', SPOILER_HELP);
  // Keep the information button outside the list of selectable options.
  const list = element('div');
  list.setAttribute('role', 'listbox');
  list.setAttribute('aria-label', 'Commands');
  list.append(...rows);
  pop.replaceChildren(head, list, ...(foot ? [foot] : []));
  pop.hidden = false;
  if (slash.at >= 0) {
    input.setAttribute('aria-activedescendant', rows[slash.at].id);
    rows[slash.at].scrollIntoView({ block: 'nearest' });
  } else input.removeAttribute('aria-activedescendant');
}
const SPOILER_HELP = 'Or write ||text|| inline, or for several lines a line with only ||, the lines, then a line with only ||.';
function slashSpoilerHelp(comp) {
  const foot = element('div', '', 'slash-foot');
  const help = element('div');
  help.hidden = true;
  help.id = comp.optPrefix + 'spoiler-help';
  const about = element('button', '', 'icon-button');
  about.type = 'button';
  about.title = 'About spoilers';
  about.setAttribute('aria-label', about.title);
  about.setAttribute('aria-controls', help.id);
  about.setAttribute('aria-expanded', 'false');
  about.append(icon('details', 16));
  about.onmousedown = e => e.preventDefault();
  about.onclick = () => {
    help.hidden = !help.hidden;
    about.setAttribute('aria-expanded', String(!help.hidden));
    if (!help.hidden) foot.scrollIntoView({ block: 'nearest' });
  };
  about.onblur = () => leaveComposer(comp);
  about.onkeydown = e => {
    if (e.key !== 'Escape') return;
    e.preventDefault();
    e.stopPropagation();
    if (!help.hidden) about.click();
    comp.input().focus({ preventScroll: true });
  };
  const code = (t) => element('code', t, 'md-code');
  const block = element('pre', '||\nhidden lines\n||', 'slash-block');
  foot.append(element('b', 'Spoilers'), about, help);
  help.append(element('span', '/spoiler <text>, or '), code('||text||'), element('span', ', or a line with only '), code('||'), element('span', ' above and below:'), block);
  return foot;
}
// The text the selected command completes to, or null when there is none.
function slashCompletion(comp = mainComp) {
  const c = slashEnabled(comp.slash.at, comp) ? comp.slash.items[comp.slash.at] : null;
  return c ? '/' + c.name + (c.args ? ' ' : '') : null;
}
function completeSlash(run, comp = mainComp) {
  const value = slashCompletion(comp);
  if (value == null) return false;
  const c = comp.slash.items[comp.slash.at];
  const input = comp.input();
  input.value = value;
  input.setSelectionRange(value.length, value.length);
  closeSlash(comp);
  comp.changed();
  // A command without arguments runs straight from the list on Enter.
  if (run && !c.args) comp.submit();
  return true;
}
function openCommands() {
  const input = $('message');
  if (input.disabled) return;
  if (!input.value.startsWith('/')) {
    if (channel) slashSaved.set(channel.channel_id, input.value);
    input.value = '/';
    bumpDraft();
  }
  input.focus();
  input.setSelectionRange(input.value.length, input.value.length);
  slash.at = -1;
  if (!slashMatches(input.value).length) { input.value = '/'; bumpDraft(); }
  drawSlash();
  syncSend();
};

// ------------------------------------------------------------ @mentions
// Typing "@" lists the members to mention (W2), as the slash list does for
// commands: arrows move, Enter or Tab writes "@Name ", Esc closes it until
// the text changes. Everyone but you is offered (in a DM, the other person).
const mention = { items: [], at: 0, start: -1, closedAt: null };
const mentionOpen = (c = mainComp) => !c.mentionPop().hidden;
function closeMention(c = mainComp) {
  const input = c.input(), pop = c.mentionPop();
  if (!pop.hidden) {
    pop.hidden = true;
    if (input.getAttribute('aria-activedescendant')?.startsWith(c.optPrefix + 'mention-opt-')) input.removeAttribute('aria-activedescendant');
  }
  input.setAttribute('aria-controls', c.slashPop().id);
  c.mention.items = [];
}
function mentionPeople(allMembers = false) {
  const me = settings?.me?.member_id;
  const dm = !allMembers && channel?.isDm ? channel.peer_id : null;
  const out = [];
  for (const [id, name] of members) {
    if (id === me || (dm != null && id !== dm) || !name) continue;
    out.push({ id, name });
  }
  return out;
}
function drawMention(comp = mainComp) {
  const input = comp.input(), mention = comp.mention;
  const at = input.selectionStart;
  const m = !input.disabled && !slashOpen(comp) && at === input.selectionEnd ? mentionQuery(input.value, at, [...members.values()]) : null;
  // Esc closed it for this text: it stays closed until the text changes.
  if (m && mention.closedAt === input.value) { closeMention(comp); return; }
  const items = m ? mentionMatches(mentionPeople(), m.query) : [];
  if (!items.length) { closeMention(comp); return; }
  const same = items.length === mention.items.length && items.every((p, i) => p.id === mention.items[i].id);
  if (!same) mention.at = 0;
  mention.items = items;
  mention.start = m.start;
  const pop = comp.mentionPop();
  const head = element('div', 'Members', 'slash-head');
  head.setAttribute('aria-hidden', 'true');
  const rows = items.map((p, i) => {
    const row = element('div', '', 'pr' + (i === mention.at ? ' on' : ''));
    row.id = comp.optPrefix + 'mention-opt-' + p.id;
    row.setAttribute('role', 'option');
    row.setAttribute('aria-selected', String(i === mention.at));
    const online = lastOnlineMembers.some((o) => o.member_id === p.id);
    row.append(avatarFor(p.id, p.name), element('b', p.name, 'mention-name'), element('span', online ? 'Online' : '', 'slash-desc'));
    row.onpointerdown = (e) => e.preventDefault();
    row.onclick = () => { mention.at = i; completeMention(comp); };
    return row;
  });
  pop.replaceChildren(head, ...rows);
  pop.hidden = false;
  input.setAttribute('aria-controls', pop.id);
  input.setAttribute('aria-activedescendant', rows[mention.at].id);
  rows[mention.at].scrollIntoView({ block: 'nearest' });
}
function completeMention(comp = mainComp) {
  const mention = comp.mention, p = mention.items[mention.at];
  const input = comp.input();
  if (!p || mention.start < 0 || input.selectionStart !== input.selectionEnd || input.selectionStart < mention.start) {
    closeMention(comp);
    return false;
  }
  input.focus();
  input.setRangeText('@' + p.name + ' ', mention.start, input.selectionStart, 'end');
  closeMention(comp);
  comp.changed();
  return true;
}
const mainComp = {
  input: () => $('message'), slashPop: () => $('slash-pop'), mentionPop: () => $('mention-pop'), optPrefix: '', slash, mention,
  changed() { bumpDraft(); syncSend(); }, submit: () => $('compose-form').requestSubmit(),
};
$('message').addEventListener('keyup', (e) => {
  if (['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key)) drawMention();
});
$('message').addEventListener('click', () => drawMention());
growText($('message'));
growText($('thread-message'));
// Select-all, PageUp and the like move the caret without a key the list knows.
document.addEventListener('selectionchange', () => {
  if (document.activeElement === $('message') && !$('mention-pop').hidden) drawMention();
  else if (document.activeElement === $('thread-message') && !$('thread-mention-pop').hidden) drawMention(threadComp);
});

function voiceRoomNamed(query) {
  const rooms = (settings?.channels || []).filter((c) => c.kind === 'voice');
  if (!query) return channel?.kind === 'voice' ? channel : rooms[0];
  const q = query.toLowerCase().replace(/^#/, '');
  return rooms.find((r) => r.name.toLowerCase() === q) || rooms.find((r) => r.name.toLowerCase().startsWith(q));
}
function callAction(action) {
  return media?.call?.connected ? media.voiceBar?.querySelector('[data-action="' + action + '"]') || media.callDock?.querySelector('[data-action="' + action + '"]') : null;
}
// Runs an action command; true when it did what it says (the composer then
// clears). Each case checks the real outcome, not just that it asked.
async function runSlash(command, args, from = null) {
  switch (command.action) {
    case 'golive': {
      const { id: room, name, reason } = shareTarget();
      if (reason) { status(reason + '.'); return false; }
      // A share already starting here (picker open, capture starting): its
      // outcome is this command's.
      if (share.active?.channel === room) {
        if (await share.begin(room)) { status('You are live in ' + name + '.'); return true; }
        status(share.error?.text || 'Going live was cancelled.');
        return false;
      }
      // Done only when the stream is publishing, not when sharing is set up.
      if (!(await share.begin(room))) { status(share.error?.text || 'Going live was cancelled.'); return false; }
      return true;
    }
    case 'watch': {
      const q = args.toLowerCase().replace(/^@/, '');
      const live = [];
      for (const [roomId, room] of media?.rooms || []) {
        for (const t of room.tracks || []) {
          if (t.kind === 'video' && t.rendition_of == null && t.member_id !== settings?.me?.member_id)
            live.push({ roomId, memberId: t.member_id, ident: { track: t.track, generation: t.generation }, name: members.get(t.member_id) || '' });
        }
      }
      const pick = q ? live.find((l) => l.name.toLowerCase() === q) || live.find((l) => l.name.toLowerCase().startsWith(q)) : live[0];
      if (!pick) { status(q ? 'No one called ' + args + ' is live.' : 'No one is live right now.'); return false; }
      return watchStream(pick.roomId, pick.memberId, pick.ident);
    }
    case 'join': {
      const room = voiceRoomNamed(args);
      if (!room) { status(args ? 'No voice room called ' + args + '.' : 'This server has no voice rooms.'); return false; }
      // A join already in progress here (mic prompt, setup): wait for it.
      if (media?.call?.channel === room.channel_id) {
        return media.joinExplicit(room.channel_id);
      }
      selectChannel(room);
      setDrawer();
      // Done only once the call is connected; cancelled setup or a failed
      // connection keeps the command.
      return media.joinExplicit(room.channel_id);
    }
    case 'leave':
      if (!media?.call) { status('You are not in a call.'); return false; }
      media.endCall();
      if (media.call) { status('Couldn’t leave the call.'); return false; }
      return true;
    case 'mute':
    case 'deafen': {
      if (!media?.call?.connected) { status('Join a voice room first.'); return false; }
      const mute = command.action === 'mute';
      if (mute && media.call.listening) {
        const call = media.call;
        if (!await media.activateMic(call) || call !== media?.call || call.muted || call.listening || media.micBlock()) return false;
        status(media.isPtt(call) ? 'Mic ready. Hold to talk.' : 'Mic on.', { kept:true });
        return true;
      }
      const state = () => mute ? !!(media.call?.muted || media.deafened) : !!media.deafened;
      const before = state();
      if (mute) media.toggleSelfMute(); else media.toggleDeafen();
      syncWorkspaceChrome();
      const after = state();
      if (after === before) {
        status(mute ? (media.deafened ? 'Undeafen first to change your mic.' : 'Your mic can’t be changed right now.') : 'Audio can’t be changed right now.');
        return false;
      }
      status(mute ? (after ? 'Mic muted.' : 'Mic on.') : (after ? 'Deafened.' : 'Undeafened.'), { kept: true });
      return true;
    }
    case 'sound': {
      const board = callAction('open-soundboard');
      if (!board || board.disabled) { status('Join a voice room to play sounds.'); return false; }
      // Opened from the composer, it pops up there.
      await openSoundboardPopover(from || $('message'));
      return true;
    }
    case 'stats': {
      const why = connectionDetails.unavailable();
      if (why) { status(why + '.'); return false; }
      connectionDetails.open();
      return true;
    }
    case 'nick': {
      if (!args) { status('Usage: /nick <name>'); return false; }
      const current = store;
      try {
        await current.host('account', { op: 'set_profile', display_name: args });
        status('You are now ' + args + '.');
        refresh();
        return true;
      } catch (err) { handleError(err, current); return false; }
    }
    default:
      status('/' + command.name + ': ' + (command.needs || 'not available') + '.');
      return false;
  }
}
// After a command: clear the invocation it ran from, wherever that channel's
// draft is now (in the composer or put away by a channel switch), but only if
// it is still that invocation; then bring back the draft the Commands chip
// set aside there.
function finishCommand(origin, revision, typed) {
  if (draftRev(origin) !== revision) return;
  if (channel?.channel_id === origin) {
    if ($('message').value !== typed) return;
    $('message').value = '';
    bumpDraft(origin);
    syncSend();
  } else {
    if ((drafts.get(origin) ?? '') !== typed) return;
    drafts.delete(origin);
    bumpDraft(origin);
  }
  restoreSlashDraft(origin);
}

// Every submit ends with 'noise:send-done' on the window ({ queued }: the
// message was taken into the outbox), after its delivery attempt; browser
// tests wait for it rather than for time.
$('compose-form').onsubmit = async (e) => {
  e.preventDefault();
  const done = { queued: false };
  try {
    await submitCompose(done);
  } finally {
    window.dispatchEvent(new CustomEvent('noise:send-done', { detail: done }));
  }
};
async function submitCompose(done) {
  closeSlash();
  closeMention();
  if (sayHi != null && sayHi === channel?.channel_id && $('message').value.trim()) {
    sayHi = null;
    composerPlaceholder();
  }
  const files = fileDrafts.get(channel?.channel_id) || [];
  if (
    sendOp ||
    slashRunning ||
    !store ||
    sessionLocked ||
    !channelSupportsChat(channel) ||
    $('message').disabled ||
    filesBlocked(files) ||
    (!files.length && !$('message').value.trim())
  )
    return;
  const current = store,
    selected = channel;
  let body = $('message').value;
  const typed = body;
  const revision = draftRev(channel.channel_id);
  const command = parseSlash(body);
  if (command) {
    slashSubmitted.add(selected.channel_id);
    const { command: c, args } = command;
    if (c.needs) { status('/' + c.name + ': ' + c.needs + '.'); return; }
    if (c.action) {
      slashRunning = true;
      runningCommand = { origin: selected.channel_id };
      syncSend();
      let done = false;
      try {
        done = await runSlash(c, args);
      } finally {
        slashRunning = false;
        runningCommand = null;
        if (store === current) syncSend();
      }
      if (done && store === current) finishCommand(selected.channel_id, revision, typed);
      return;
    }
    body = c.text(args);
    if (!body && !files.length) { status('Usage: /' + c.name + ' ' + c.args); return; }
  }
  const release = takeSend();
  // As in sendQuickMessage: the reply is the one shown when this was sent.
  const reply = replyingTo;
  try {
    // Resolves only when the insert committed with the session unlocked
    // (lockedInsert); a lock after that leaves the composer as it is.
    await current.queue(selected.channel_id, body, files, reply ? { reply_to_seq: reply.seq } : {});
    if (current !== store || sessionLocked) return release();
    done.queued = true;
    if (replyingTo === reply) setReply(null);
    removeQueuedFiles(selected.channel_id, files);
    if (selected.channel_id === channel?.channel_id) {
      drawDraftFiles();
      // Sending reads the channel and brings the reader to the present.
      feedView.newAfter = null;
      feedView.pending = 0;
      stickFeed();
      markRead(true);
    }
    if (command) finishCommand(selected.channel_id, revision, typed);
    else if (draftRev(selected.channel_id) === revision) {
      if (selected.channel_id === channel?.channel_id) $('message').value = '';
      else if (drafts.get(selected.channel_id) === typed) drafts.delete(selected.channel_id);
      bumpDraft(selected.channel_id);
    }
    // Queued: the next message can go while this one syncs.
    release();
    if (navigator.onLine) await current.syncOne(selected.channel_id);
  } catch (err) {
    handleError(err, current);
  } finally {
    release();
  }
}
$('message').oninput = () => {
  bumpDraft();
  slashSubmitted.delete(channel?.channel_id);
  const nowMs = Date.now();
  const value = $('message').value;
  if (store && channelSupportsChat(channel) && navigator.onLine && nowMs - lastTypingSent > 3000 && value.trim() && !value.startsWith('/')) {
    lastTypingSent = nowMs;
    store.host('typing', { op: 'set', channel_id: channel.channel_id }).catch(() => {});
  }
  if (/^\/[a-z]*$/i.test(value)) { if (!slashOpen()) slash.at = -1; drawSlash(); }
  else if (slashOpen()) closeSlash();
  if (mention.closedAt !== value) mention.closedAt = null;
  drawMention();
  // Typing a different draft keeps it; the set-aside one is dropped.
  if (!value.startsWith('/')) slashSaved.delete(channel?.channel_id);
  syncSend();
};
$('message').addEventListener('blur', () => leaveComposer(mainComp));
$('message').onkeydown = (e) => {
  if (composing(e)) return;
  if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); if (!e.repeat) acceptReturn($('message')); return; }
  // With something open over the feed, Esc is its own (overlayOpen).
  if (e.key === 'Escape' && overlayOpen()) return;
  if (mentionOpen()) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const n = mention.items.length;
      mention.at = (mention.at + (e.key === 'ArrowDown' ? 1 : -1) + n) % n;
      drawMention();
      return;
    }
    if (e.key === 'Tab' && !e.shiftKey) {
      e.preventDefault();
      completeMention();
      return;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      mention.closedAt = $('message').value;
      closeMention();
      return;
    }
  }
  if (slashOpen()) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      moveSlash(e.key === 'ArrowDown' ? 1 : -1);
      drawSlash();
      return;
    }
    if (e.key === 'Tab' && !e.shiftKey) {
      // Tab completes when there is something to complete; otherwise it
      // leaves the composer as usual.
      const value = slashCompletion();
      if (value != null && value !== $('message').value) { e.preventDefault(); completeSlash(false); }
      else closeSlash();
      return;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      closeSlash();
      if (/^\/[a-z]*$/i.test($('message').value)) restoreSlashDraft();
      return;
    }
  }
  // ArrowUp in an empty composer edits your last message.
  if (e.key === 'ArrowUp' && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey && !$('message').value && editLastOwn()) {
    e.preventDefault();
    return;
  }
  if (e.key === 'Escape' && replyingTo) {
    e.preventDefault();
    e.stopPropagation();
    setReply(null);
  }
};
$('account-refresh').onclick = () => store?.offlineView ? tryOnline(true) : refresh();
window.addEventListener('noise:refresh', () => refresh());

// ------------------------------------------------- palette and shortcuts
// Work package 9: the command palette (Ctrl K), the shortcut sheet (?) and
// the keyboard shortcuts from shortcuts.mjs. This file gives the palette
// its data: this server's places in sidebar order, its people and the
// actions that make sense right now.
function sidebarPlaces({ collapsed = true } = {}) {
  const known = new Map([...(settings?.channels || []), ...dmList].map((c) => [c.channel_id, c]));
  const out = [], seen = new Set();
  for (const button of sidebarRows()) {
    if (button.closest('#inbox-list')) continue;
    const c = known.get(Number(button.dataset.id));
    if (!c || seen.has(c.channel_id)) continue;
    if (!collapsed && button.closest('.is-collapsed') && c.channel_id !== channel?.channel_id) continue;
    seen.add(c.channel_id);
    out.push({ c, button, section: button.closest('.channel-section')?.querySelector('.sec-toggle span')?.textContent || (c.isDm ? 'Direct Messages' : '') });
  }
  // Every conversation in inbox order: the inbox's find box narrows its
  // rows, not the palette or Alt ↑ ↓ and next unread.
  for (const c of inboxEntries(dmList)) {
    if (seen.has(c.channel_id)) continue;
    seen.add(c.channel_id);
    out.push({ c, button: sidebarRow(c.channel_id), section: 'Direct Messages' });
  }
  return out;
}
const liveNames = (roomId) => [...new Set((media?.rooms?.get(roomId)?.tracks || [])
  .filter((t) => t.kind === 'video' && t.rendition_of == null)
  .map((t) => t.member_id === settings?.me?.member_id ? 'You' : members.get(t.member_id) || 'Member'))];
function placeItem({ c, section }) {
  const view = channelUnread(c);
  const item = {
    type: c.isDm ? 'dm' : c.kind === 'voice' ? 'voice' : 'text', id: c.channel_id, name: c.name, section, private: !!c.private,
    unread: { bold: !!view.bold, mentions: view.mentions || 0, muted: !!view.muted }, channel: c,
  };
  if (c.kind === 'voice') {
    item.room = { here: media?.call?.channel === c.channel_id, count: media?.rooms?.get(c.channel_id)?.occupants?.length || 0, live: liveNames(c.channel_id) };
  }
  return item;
}
// Live streams you could watch (not your own, not watched yet).
function watchable() {
  const out = [];
  for (const [roomId, room] of media?.rooms || []) {
    for (const t of room.tracks || []) {
      if (t.kind !== 'video' || t.rendition_of != null || t.member_id === settings?.me?.member_id) continue;
      if (media.watching?.has?.([roomId, t.track, t.generation, t.member_id].join('/'))) continue;
      out.push({ roomId, memberId: t.member_id, ident: { track: t.track, generation: t.generation }, name: members.get(t.member_id) || 'Member', room: roomName(roomId) });
    }
  }
  return out;
}
const membersShown = () => isNarrowRoster() ? document.body.dataset.peopleOpen === 'true' : $('people-toggle').getAttribute('aria-pressed') === 'true';
// Connection details (mockup: "Connection popover (click any ping)").
// WP7 builds the popover: it sets `open` and makes `unavailable` return
const connectionDetails = {
  unavailable: () => (media?.call && (media.call.connected || media.call.net === 'failed') ? '' : 'Join a call to see connection details'),
  open: () => media?.openConnection(),
};
function paletteActions() {
  if (!store || !settings) return [];
  const out = [];
  const add = (a) => out.push({ type: 'action', ...a });
  if (threadView.root != null && !$('thread-message').disabled) {
    add({ id: 'thread-commands', label: 'Commands in thread', icon: 'codei', slash: '/', keywords: 'slash reply', run: openThreadCommands });
  }
  if (channelSupportsChat(channel) && !$('message').disabled && !threadCovers()) {
    add({ id: 'commands', label: threadView.root == null ? 'Commands' : 'Commands in chat',
      icon: 'codei', slash: '/', keywords: 'slash message', run: () => {
        if (channel?.kind === 'voice' && !voiceChatOpen) setVoiceChatOpen(true, false);
        openCommands();
      } });
  }
  const call = media?.call;
  const target = shareTarget();
  if (!target.reason && !share.active)
    add({ id: 'golive', ...actionLabel('Go live in ', target.name), icon: 'share', keys: 'golive', keywords: 'stream share screen', suggest: true, run: () => runSlash({ action: 'golive' }, '') });
  if (call?.connected) {
    const dock = callAction('share-voice-screen');
    if (share?.active?.live) add({id:'sharing',label:'Sharing options',icon:'radio',keywords:'stream source quality audio stop',run:()=>share.activate(call.channel,media.call.dockShare.checkVisibility() ? media.call.dockShare : dock)});
    if (media.selectedRoom !== call.channel)
      add({ id: 'open-call', ...actionLabel('Open the ', call.name, ' call'), icon: 'vol', meta: 'Voice panel', keywords: 'return voice stage', suggest: true, opens: call.channel, run: () => media.openRoom?.(call.channel) });
  }
  const muted = $('me-mute').getAttribute('aria-pressed') === 'true';
  const deaf = $('me-deafen').getAttribute('aria-pressed') === 'true';
  // The me strip's buttons decide; a disabled one is listed with why, and
  // Enter on it does nothing.
  const why = (button, reason) => (button.disabled ? reason : undefined);
  add({ id: 'mute', label: media?.call?.listening ? 'Turn on microphone' : muted ? 'Unmute your microphone' : 'Mute your microphone', icon: muted ? 'mic' : 'micoff', keys: 'mute', keywords: 'mic microphone',
    disabled: why($('me-mute'), deaf ? 'Undeafen first' : 'You joined listen-only'), run: () => $('me-mute').click() });
  add({ id: 'deafen', label: deaf ? 'Undeafen' : 'Deafen', icon: deaf ? 'head' : 'headoff', keys: 'deafen', keywords: 'sound audio',
    disabled: why($('me-deafen'), 'Not available now'), run: () => $('me-deafen').click() });
  add({ id: 'connection', label: 'Show connection details', icon: 'pulse', keys: 'connection', slash: '/stats', keywords: 'stats ping latency network quality', suggest: !!call?.connected,
    disabled: connectionDetails.unavailable(), run: () => connectionDetails.open() });
  for (const view of media?.watching.values() || []) add({ id: 'stop:' + view.key, label: 'Stop watching ' + (media.rooms.get(view.channel)?.members.get(view.track.member_id) || 'stream'), icon:'x', keys:'stream-stop', run: () => media.stopWatch(view.key, true) });
  if (call) add({ id: 'leave', ...actionLabel('Leave ', call.name), icon: 'phoneoff', slash: '/leave', keywords: 'hang up disconnect call', run: () => media.endCall() });
  for (const w of watchable()) add({ id: 'watch:' + w.roomId + ':' + w.memberId, ...actionLabel('Watch ', w.name + '’s', ' stream'), icon: 'eye', slash: '/watch', keywords: 'live stream', run: () => watchStream(w.roomId, w.memberId, w.ident) });
  if (channel && channelSupportsChat(channel) && (stateOf(channel.channel_id)?.unread || feedView.newAfter != null))
    add({ id: 'mark-read', ...actionLabel('Mark ', (channel.isDm ? channel.name : '#' + channel.name), ' read'), icon: 'check', keys: 'mark-read', run: () => clearNew() });
  const places = sidebarPlaces();
  if (places.some((p) => p.c.channel_id !== channel?.channel_id && isUnreadStop(p.c)))
    add({ id: 'unread-next', label: 'Go to the next unread channel', icon: 'down', keys: 'unread-next', run: () => stepUnread() });
  add({ id: 'channel-prev', label: 'Go to the previous channel', icon: 'up', keys: 'channel-prev', run: () => stepChannel(-1) });
  add({ id: 'channel-next', label: 'Go to the next channel', icon: 'down', keys: 'channel-next', run: () => stepChannel(1) });
  if (channel && readStates.has(channel.channel_id) && !sessionLocked)
    add({ id: 'notify', ...actionLabel('Notification settings for ', (channel.isDm ? channel.name : '#' + channel.name)), icon: 'bell', meta: 'Channel menu', keywords: 'mute notifications', run: () => openNotifyMenu(channel, [$('head-notifications'), $('head-more'), $('channel-name')].find(el => el.checkVisibility())) });
  if (channel?.kind !== 'voice' || isNarrowRoster()) add({ id: 'members', label: membersShown() ? 'Hide members' : 'Show members', icon: 'users', meta: 'Header', keywords: 'people roster', run: () => $('people-toggle').click() });
  if (!$('invite-friend').hidden) add({ id: 'invite', label: 'Invite people', icon: 'adduser', meta: 'Server menu', keywords: 'invite link', run: () => $('invite-friend').click() });
  add({ id: 'settings', label: 'Open settings', icon: 'gear', keys: 'settings', keywords: 'preferences', run: () => $('open-settings').click() });
  if (!$('sl-shortcuts').hidden) add({ id: 'keybinds', label: 'Change keybinds', icon: 'keys', meta: 'Settings', keywords: 'shortcuts hotkeys keys', run: () => settings?.open('keybinds') });
  add({ id: 'theme', label: 'Change theme', icon: 'paint', meta: 'Settings', keywords: 'appearance dark light density', run: () => settings?.open('appearance') });
  if (!$('sl-shortcuts').hidden) add({ id: 'shortcuts', label: 'Show keyboard shortcuts', icon: 'keys', keys: 'shortcuts', keywords: 'help keys', run: () => shortcutSheet.open() });
  return out;
}
// Actions for one row (→ in the palette).
function placeActions(item) {
  const out = [];
  const add = (a) => out.push({ type: 'action', ...a });
  if (item.type === 'person') {
    add({ id: 'dm', ...actionLabel('Message ', item.name), icon: 'chat', run: () => openDirectMessage(item.id) });
    return out;
  }
  const c = item.channel;
  const name = item.type === 'text' ? '#' + item.name : item.name;
  if (item.type === 'voice') {
    if (item.room?.here) add({ id: 'open', ...actionLabel('Open the ', item.name, ' call'), icon: 'focus', run: () => paletteActivate(item) });
    else {
      add({ id: 'join', ...actionLabel(media?.call ? 'Switch to ' : 'Join ', item.name), icon: 'vol', enter: (media?.call ? 'switch to ' : 'join ') + item.name, run: () => paletteActivate(item) });
      add({ id: 'listen', ...actionLabel('Join ', item.name, ' listening only'), icon: 'head', run: () => { selectChannel(c); setDrawer(); media?.joinExplicit(c.channel_id, 'listen'); } });
      add({ id: 'view', ...actionLabel('Show ', item.name, ' without joining'), icon: 'eye', run: () => { selectChannel(c); setDrawer(); } });
    }
    for (const w of watchable().filter((x) => x.roomId === c.channel_id))
      add({ id: 'watch:' + w.memberId, ...actionLabel('Watch ', w.name + '’s', ' stream'), icon: 'eye', slash: '/watch', run: () => watchStream(w.roomId, w.memberId, w.ident) });
  } else add({ id: 'open', ...actionLabel('Open ', name), icon: item.type === 'dm' ? 'at' : 'hash', run: () => paletteActivate(item) });
  if (readStates.has(c.channel_id) && !sessionLocked) {
    const row = sidebarRow(c.channel_id);
    add({ id: 'notify', ...actionLabel('Notification settings for ', name), icon: 'bell', run: () => openNotifyMenu(c, row?.checkVisibility() ? row : [$('head-notifications'), $('head-more'), $('channel-name')].find(el => el.checkVisibility())) });
  }
  return out;
}
// W238: selecting a voice room joins at once (or switches, keeping call state).
function paletteActivate(item) {
  if (item.type === 'person') { openDirectMessage(item.id); return; }
  const c = item.channel;
  setDrawer();
  if (item.type === 'voice') {
    if (media?.call?.channel === c.channel_id) { media.openRoom?.(c.channel_id); return; }
    selectChannel(c);
    media.joinExplicit(c.channel_id);
    return;
  }
  revealInboxRow(c);
  selectChannel(c);
  if (!$('message').disabled) $('message').focus({ preventScroll: true });
}
// A conversation the inbox's find box hides: the box is cleared so its row
// shows as the current one.
function revealInboxRow(c) {
  if (!c?.isDm || !inboxQuery || sidebarRow(c.channel_id)) return;
  inboxQuery = $('inbox-find').value = '';
  renderInbox();
}
// Alt ↑ / ↓ and Alt Shift ↓: through the sidebar's order (collapsed
// sections skipped). A voice room is shown, never joined.
function goPlace(c) {
  const focusedRow = document.activeElement?.closest?.('#channels, #inbox-list');
  revealInboxRow(c);
  selectChannel(c);
  if (focusedRow) sidebarRow(c.channel_id)?.focus({ preventScroll: true });
}
function stepChannel(dir) {
  const list = sidebarPlaces({ collapsed: false }).map((p) => p.c);
  if (!list.length) return false;
  const at = list.findIndex((c) => c.channel_id === channel?.channel_id);
  goPlace(list[(at + dir + list.length) % list.length]);
}
function isUnreadStop(c) {
  const view = channelUnread(c);
  return !!view.mentions || (view.bold && !view.muted);
}
function stepUnread() {
  const list = sidebarPlaces().map((p) => p.c);
  const at = list.findIndex((c) => c.channel_id === channel?.channel_id);
  for (let i = 1; i < list.length + 1; i++) {
    const c = list[(at + i + list.length) % list.length];
    if (c.channel_id !== channel?.channel_id && isUnreadStop(c)) { goPlace(c); return; }
  }
  status('No unread channels.');
}
function desktopState() {
  if (!window.__noiseDesktop || !settings?.desktop) return null;
  const d = settings.desktop;
  return { ...d, globalHotkeys: d.globalHotkeys !== false, pttEnabled: !!d.pttEnabled, pttLabel: d.pttLabel || '' };
}
palette = new Palette({
  sources: () => !store || !settings ? [] : [{
    id: 'here', server: serverName(), here: true,
    places: sidebarPlaces().map(placeItem),
    people: [...profiles.values()].filter((m) => m.member_id !== settings.me.member_id).map((m) => ({
      type: 'person', id: m.member_id, name: m.display_name || members.get(m.member_id) || 'Member',
      online: lastOnlineMembers.some((o) => o.member_id === m.member_id),
      avatar: () => settings.badge('member', m, m.display_name),
    })),
  }],
  actions: paletteActions,
  itemActions: placeActions,
  context: () => ({
    call: media?.call ? { id: media.call.channel, name: media.call.name } : null,
    channelId: channel?.channel_id ?? null,
    joinChoice: id => media?.joinChoice(id) || 'mic',
    savedJoinChoice: id => media?.savedDeviceJoinChoice(id) ?? null,
  }),
  activate: paletteActivate,
  profile: () => store?.p || null,
});
// The global mute and deafen keys the page leaves to the Windows app's hook.
// Before getState answers, the ones the last launch saved (settings.mjs
// applyDesktopState); with none saved, the app's defaults. A field an older
// app does not report is its fixed default.
function desktopKeys() {
  if (!window.__noiseDesktop || isMacApp()) return null;
  let d = desktopState();
  if (!d) {
    try { d = JSON.parse(localStorage.getItem(DESKTOP_KEYS_STORE) || 'null'); } catch { d = null; }
    d ||= { globalHotkeys: true };
  }
  return { globalHotkeys: d.globalHotkeys !== false, muteVk: d.muteVk ?? 77, muteMods: d.muteMods ?? 3, deafenVk: d.deafenVk ?? 68, deafenMods: d.deafenMods ?? 3 };
}
shortcutSheet = new ShortcutSheet({ desktop: desktopState, openKeybinds: () => settings?.open('keybinds') });
// shell.js's entry points (the Jump box, the statusline) and the keys.
window.addEventListener('noise:palette', (e) => {
  if (!store || $('panes').hidden) return;
  e.preventDefault();
  palette.open();
});
window.addEventListener('noise:shortcuts', (e) => {
  if (!store || $('panes').hidden || $('sl-shortcuts').hidden) return;
  e.preventDefault();
  shortcutSheet.open();
});
window.addEventListener('noise:unread', () => palette.refresh());
// Noise for Windows changes voice state from outside the page (tray,
// global hotkeys): the palette follows once the page has applied it.
for (const type of ['noise-desktop-action', 'noise-desktop-ptt', 'noise-desktop-prefs']) window.addEventListener(type, () => setTimeout(() => palette.refresh()));
const drawerOpen = () => document.body.dataset.navOpen === 'true' || document.body.dataset.peopleOpen === 'true';
// Noise for Windows registers mute and deafen system-wide, but its hook
// does not see them while Noise itself is in front: the page acts on its
// keys then, once per press whichever side sees it first (desktopDedupe).
// Like the global keys, they work with a dialog open or in a text field,
// so this runs before the shortcut gate (inAppKey); only while Settings
// records a key are they left to the recorder.
const desktopKeyFor = (e) => desktopToggleFor(desktopKeys(), e);
const recordingKey = () => !!document.querySelector('.is-recording, .is-capturing, .kb-key .rec');
window.addEventListener('keydown', (e) => {
  if (!store || $('panes').hidden || composing(e) || recordingKey()) return;
  const id = desktopKeyFor(e);
  if (!id) return;
  e.preventDefault();
  if (e.repeat || !desktopDedupe.take(id, 'page')) return;
  // The call is on another server open in Noise for Windows: it goes there.
  if (media?.call || !sendVoiceKey({ action: 'toggle-' + id })) $('me-' + id).click();
}, { capture: true });
// In the Mac app these keys are the page's own, so a call on another open
// server gets them from here (Windows: the listener above).
const macVoiceKey = (action) => isMacApp() && !media?.call && sendVoiceKey({ action });
installShortcuts({
  palette: () => { window.dispatchEvent(new CustomEvent('noise:palette', { cancelable: true, detail: { source: 'keyboard' } })); },
  shortcuts: () => !window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true })),
  settings: () => { $('open-settings').click(); },
  'channel-prev': () => stepChannel(-1),
  'channel-next': () => stepChannel(1),
  'unread-next': () => stepUnread(),
  // Shift Esc: like Esc with nothing open (a drawer or popup open: Esc's
  // own handler closes it and nothing is read).
  'mark-read': () => {
    if (overlayOpen() || drawerOpen() || !chatVisible()) return false;
    clearNew();
  },
  mute: () => {
    if (media?.call?.listening) media.toggleSelfMute();
    else if (!macVoiceKey('toggle-mute')) $('me-mute').click();
  },
  deafen: () => { if (!macVoiceKey('toggle-deafen')) $('me-deafen').click(); },
  golive: () => {
    if (share?.active?.live) { share.stop(); return; }
    runSlash({ action: 'golive' }, '');
  },
  'return-call': () => media?.call ? media.openRoom(media.call.channel) : false,
  'leave-call': () => media?.call ? media.endCall() : false,
  ...Object.fromEntries(['stats','pop','theater','full','stop'].map(action => ['stream-' + action, e => {
    const stage = action === 'stats' ? '.voice-stage.is-stream-focus' :
      action === 'theater' ? '.voice-stage.is-stream-focus:not(.stream-duo)' : '.voice-stage';
    const figure = e.target.closest?.(stage + ' .media-tile:not(.stream-ended)');
    if (action !== 'stop' && figure?.querySelector('[data-playback=secondary]')) return false;
    const control = figure?.querySelector('[data-stream-action="' + action + '"]');
    if (control && !control.disabled) { control.click(); return true; }
    // W on a person's tile (or its Watch) watches that person's stream; on
    // the stage elsewhere, the first stream not yet watched.
    if (action === 'stop' && e.target.closest?.('.voice-stage')) {
      const tile = e.target.closest('.voice-participant');
      const watch = tile ? tile.querySelector('.tile-watch:not(:disabled)')
        : !figure && media?.participants.querySelector('.tile-watch:not(:disabled)');
      if (watch) { watch.click(); return true; }
    }
    return false;
  }])),
  connection: () => {
    const why = connectionDetails.unavailable();
    if (why) { status(why + '.'); return; }
    connectionDetails.open();
  },
}, {
  // Signed in. Whether a key counts at all (a modal dialog, a text field,
  // a control that uses the key) is the gate's: shortcuts.mjs inAppKey.
  ready: () => !!store && !$('panes').hidden,
  // The Windows app's mute and deafen keys: the listener above acted on
  // them already (or Settings is recording one).
  skip: (_id, e) => !!desktopKeyFor(e) || macOwnsKey(e, media?.call?.connected && media.isPtt(media.call)),
});
paintHints();
window.addEventListener('noise:keybinds', () => { paintHints(); syncNavFold(); media?.drawStage?.(); });
// Noise for Windows (WebView2) injects `window.__noiseDesktop`; browsers see none of this.
if (window.__noiseDesktop && !isMacApp()) {
  const openLauncher = () => {
    try { $('server-menu')?.hidePopover?.(); } catch {}
    try { Promise.resolve(window.__noiseDesktop.openLauncher?.()).catch(() => {}); } catch {}
  };
  for (const id of ['desktop-switch-server']) {
    const control = $(id);
    if (!control) continue;
    control.hidden = false;
    control.onclick = openLauncher;
  }
  // Joining voice here left voice on another open server.
  window.addEventListener('noise-desktop-voice-moved', (e) => leftVoice(e.detail?.from));
}
function leftVoice(server) {
  const from = typeof server === 'string' ? server.slice(0, 60) : '';
  status(from ? 'Left voice on ' + from + '.' : 'Left voice on your other server.');
}
const SIGNING_OUT = 'Signed out on this device. Confirming with the server…';
$('logout').onclick = async () => {
  const current = store;
  if (!current) return;
  $('logout').disabled = true;
  try {
    const pending = await current.pauseSignOut();
    if (pending.some((o) => o.kind === 'delete')) {
      await current.flushDeletesForSignOut().catch(() => {});
    }
    const remaining = await current.outbox();
    const unsent = remaining.filter((o) => o.kind !== 'delete');
    const pendingDeletes = remaining.filter((o) => o.kind === 'delete');
    const leadParts = [];
    if (unsent.length) leadParts.push(unsent.length === 1 ? '1 unsent message on this device will be deleted.' : unsent.length + ' unsent messages on this device will be deleted.');
    if (pendingDeletes.length) leadParts.push(pendingDeletes.length === 1 ? '1 pending message deletion hasn’t reached the server yet and will be cancelled.' : pendingDeletes.length + ' pending message deletions haven’t reached the server yet and will be cancelled.');
    if (
      leadParts.length &&
      !(await askConfirm({
        title: 'Sign out?',
        lead: leadParts.join(' '),
        action: 'Sign out',
        danger: true,
      }))
    ) {
      await current.pauseSignOut(false);
      current.scheduleDeletes();
      return;
    }
    clearDeleteUndoUI();
    const token = current.token;
    // The page leaves when the local purge commits (the store's
    // 'signedout'); the host's answer is reported when it comes.
    const result = await current.confirmSignOut();
    if (store === current) {
      dropSession(token);
      loginScreen(SIGNING_OUT);
    }
    if ($('login-status').textContent === SIGNING_OUT)
      $('login-status').textContent = result.remoteRevoked ? '' : 'Signed out on this device. The server couldn’t confirm sign-out.';
  } catch (e) {
    handleError(e, current);
  } finally {
    $('logout').disabled = false;
  }
};
window.addEventListener('online', () => {
  if (!checkSessionExpiry()) refresh();
});
window.addEventListener('pagehide', () => {
  pageHidden = true;
  const current = store;
  if (!current || !presenceClient || preservingCall) return;
  const leave = () => {
    if (pageHidden && current === store) current.leaveWorkspace(presenceClient).catch(() => {});
  };
  if (rosterRequest) rosterRequest.task.then(leave);
  else leave();
});
window.addEventListener('pageshow', () => {
  if (checkSessionExpiry()) return;
  if (pageHidden) { pageHidden = false; refresh(); }
  // Back from the back/forward cache or a sleep: the loop ended while hidden.
  if (store && !eventLoopCancel && navigator.onLine && !sessionLocked && !store.offlineView) startEventLoop(store);
});
window.addEventListener('offline', () => {
  syncInviteRows();
  offlineEpoch++;
  remoteVoice = null;
  voiceStatusKnown = false;
  drawVoiceTransfer();
  if (media) media.handleOffline();
  else share?.stop();
  if (store) {
    rosterRequest = null;
    lastOnlineMembers = [];
    drawOnlineMembers([], 'Offline');
    channelsView = { store: null, signature: '', groups: [] };
    for (const group of $('channels').querySelectorAll('.live-room')) {
      group.querySelector('.room-members')?.remove();
      const join = group.querySelector('.voice-channel');
      join.querySelector('.channel-meta')?.remove();
      join.disabled = true;
      join.setAttribute('aria-pressed', 'false');
      join.title = 'Offline';
      join.removeAttribute('aria-label');
      // During offline grace the capture is still live. Keep its Stop
      // control available even for a share outside a voice call.
      const stop = group.querySelector('[data-action="share-screen"][aria-pressed="true"]');
      group.replaceChildren(join);
      if (stop) group.append(stop);
    }
    status('Offline · Messages stay queued on this device.', { sticky: true });
    syncWorkspaceChrome();
  }
});
// The fallback: a full refresh every 20 s (only the heartbeat while hidden
// or while one runs), for anything an event did not bring. Tests that prove
// event delivery turn the full refresh off (`window.__noiseTest =
// { periodicRefresh: false }`, set before the page loads); the heartbeat,
// which keeps this client's presence lease, goes on. Only a page a test host
// served (NOISE_WEB_TEST_HOOKS=1 puts the mark in its head) honours that;
// a production host's page ignores it.
const testHooks = document.querySelector('meta[name="noise-test-hooks"][content="on"]') ? window.__noiseTest : undefined;
setInterval(() => {
  // Offline (rc.3 FUNC-01) the offline banner's retries ask the host.
  if (!store || !navigator.onLine || sessionLocked || store.offlineView) return;
  if (document.hidden || refreshing || testHooks?.periodicRefresh === false) refreshOnline(store);
  else refresh();
}, 20000);
document.addEventListener('visibilitychange', () => {
  if (!document.hidden && !checkSessionExpiry() && store && navigator.onLine && !sessionLocked && !store.offlineView) {
    refresh();
    if (!eventLoopCancel) startEventLoop(store);
  }
});
function updateIdle() {
  return !pageHidden && !media?.call && !media?.pendingMove && !remoteVoice && !share?.active && !media?.watching?.size
    && (!store || (voiceStatusKnown && !sessionLocked));
}
function resumableCall() {
  const call = media?.call;
  if (!store || !call?.connected || !call.voiceId || !voiceStatusKnown || remoteVoice || pageHidden ||
      sessionLocked || media.networkOffline || media.hostDown || call.net === 'retry' || call.net === 'failed' ||
      share?.active || media.watching?.size || media.privateTester) return null;
  return call;
}

// Only the explicit update button can leave a one-use intent. Keep the old
// lease alive over navigation so the new page has to match its exact ID.
// A later transfer, disconnect, expiry or change of user always wins.
function preserveForUpdate(call) {
  try {
    sessionStorage.setItem(resumeKey, JSON.stringify({
      member: media.memberId, pin: store.pin, channel: call.channel, voice: call.voiceId,
      mode: voiceMode(call), deafened: !!media.deafened, ptt: media.isPtt(call), time: Date.now(),
    }));
    preservingCall = true;
    return true;
  } catch { return false; }
}
// Closing or leaving the page ends a call. The browser asks first (A28); the
// apps have their own notice, and an update brings the call back.
if (!window.__noiseDesktop && !isMacApp()) window.addEventListener('beforeunload', (e) => {
  if (!preservingCall && (media?.call || share?.active)) e.preventDefault();
});
async function resumeAfterUpdate(intent) {
  if (!intent || !store || !voiceStatusKnown || !navigator.onLine || sessionLocked || media?.call ||
      !remoteVoice || intent.member !== media.memberId || intent.pin !== store.pin ||
      intent.channel !== remoteVoice.channel_id || intent.voice !== remoteVoice.id ||
      Date.now() - intent.time > 45000 || Date.now() < intent.time || !media.rooms.has(intent.channel)) return;
  const current = store;
  const mode = remoteVoice.mode === 'listen' || intent.mode === 'listen' ? 'listen' : 'mic';
  const muted = intent.mode !== 'mic' || remoteVoice.mode !== 'mic' || intent.deafened ||
    (intent.ptt && !media.isPtt({ mode: media.preferences?.transmit }));
  const transfer = { ...remoteVoice, mode: mode === 'listen' ? mode : muted ? 'muted' : 'mic', reload: true };
  if (intent.deafened) media.deafened = true;
  const ok = await media.confirmJoin(intent.channel, mode, transfer);
  if (!ok && current === store && !media?.call) status('Couldn’t rejoin automatically. Check voice and try again.');
}

setUpdateGuard(updateIdle, async () => {
  const current = store;
  return !current || (await refreshOnline(current, null, true) === 'ok' && current === store && updateIdle());
}, resumableCall, preserveForUpdate);

loginScreen();
function readInviteFromLocation() {
  if (!location.hash) return;
  // Another server's inbox row opens this server with #dms (shell.js).
  if (location.hash === '#dms') {
    history.replaceState(null, '', location.pathname);
    if (store) openInbox({ drawer: true });
    else pendingInbox = true;
    return undefined;
  }
  // An earlier conversation's Open home (cross-dm.mjs): shown only once
  // this server confirms its key, and that conversation and agreement are home here.
  const home = /^#dm-home=([0-9a-f]{64})\.(\d{1,15})\.([0-9a-f]{64})$/.exec(location.hash);
  if (home) {
    history.replaceState(null, '', location.pathname);
    crossDm.arrive(home[1], Number(home[2]), home[3]);
    if (store) crossDm.load({ force: true });
    return undefined;
  }
  const own = parseClientLink(location.hash);
  if (own) {
    history.replaceState(null, '', location.pathname);
    // A worker tap is a channel link, never a request to join voice.
    setPendingRoom(null);
    pendingLink = own;
    if (store && settings?.channels) followLink();
    return undefined;
  }
  const link = location.href;
  history.replaceState(null, '', location.pathname);
  // Signed out: the invite page (it shows a malformed link as not recognised).
  if (!store) invitePage.show(link);
  try {
    const { pin, room } = inviteParts(link);
    if (store && pin === store.pin && room != null) {
      setPendingRoom(room);
      requestRefresh();
      return pin;
    }
    if (!store) setPendingRoom(room);
    if (store)
      status(
        pin === store.pin
          ? 'You are already connected to this server.'
          : 'The invite fingerprint differs from the connected host.',
      );
    return pin;
  } catch (e) {
    if (store) status(errorMessage(e));
    return null;
  }
}
bindSidebar();
bindChannelHeader();
const invitePin = readInviteFromLocation();
window.addEventListener('hashchange', readInviteFromLocation);
if (isMacApp()) {
  $('mac-switch').onclick = () => {
    $('username').readOnly = false;
    $('username').value = $('password').value = '';
    $('mac-options').open = false;
    $('username').focus();
  };
  $('mac-retry').onclick = async () => {
    if ($('submit-login').disabled || store) return;
    $('mac-switch').disabled = $('mac-retry').disabled = $('submit-login').disabled = true;
    $('login-status').textContent = 'Checking Keychain…';
    try { await restoreSavedSession(true); }
    finally { $('mac-switch').disabled = $('mac-retry').disabled = $('submit-login').disabled = false; }
  };
}
// The saved login can be retried without asking for the password or
// retaining a token in the button. Re-read storage and the original expiry.
$('saved-retry').onclick = async () => {
  if (store || entryBlocked || $('submit-login').disabled) return;
  $('saved-retry').hidden = true;
  $('submit-login').disabled = true;
  $('login-status').textContent = 'Signing in…';
  try { await restoreSavedSession(); }
  finally {
    $('submit-login').disabled = false;
    if (!store && $('login-status').textContent === 'Signing in…') $('login-status').textContent = '';
  }
};
if (entryBlocked) $('submit-login').disabled = true;
else await restoreSavedSession();

async function restoreSavedSession(retry = false) {
  const restoringAt = sessionAttempt;
  let saved = null;
  let expiredSession = null;
  let desktopLoaded = false;
  if (!isMacApp()) try {
    const rawTab = JSON.parse(sessionStorage.getItem(sessionKey));
    const tab = normalizeTabSession(rawTab);
    if (tab.status === 'valid') saved = tab.session;
    else if (tab.status === 'expired') {
      expiredSession = tab;
      sessionStorage.removeItem(sessionKey);
      await forgetRememberedSession(tab.token).catch(() => {});
    }
  } catch {}
  if (!saved) {
    let raw;
    if (isMacApp()) {
      $('submit-login').disabled = true;
      try {
        raw = await window.__noiseDesktop.loadSession(retry);
        keychainUnavailable = false;
        $('username').readOnly = false;
        if (retry) $('login-status').textContent = raw ? '' : 'No saved sign-in. Use your password.';
      } catch {
        keychainUnavailable = true;
        const hint = macAccountHint();
        if (!retry && hint && !$('username').value && (!invitePin || invitePin === hint.pin)) {
          $('username').value = hint.username;
          $('username').readOnly = true;
        }
        if (retry) $('login-status').textContent = 'Keychain is still unavailable.';
        if (!joining && !invitePage.link && !store) $($('username').value ? 'password' : 'username').focus();
        return;
      } finally {
        $('submit-login').disabled = false;
        syncRememberFields();
      }
    } else raw = await window.__noiseDesktop?.loadSession?.().catch(() => null);
    const stored = normalizeTabSession(raw);
    if (stored.status === 'valid' && isMacApp()) {
      if (!stored.session.remembered || !Number.isSafeInteger(raw.memberId)) {
        $('login-status').textContent = 'This saved sign-in couldn’t be verified. Use your password.';
        return;
      }
      saved = { ...stored.session, expectedMember: raw.memberId };
    } else if (stored.status === 'valid') saved = stored.session;
    else if (stored.status === 'expired') {
      expiredSession = stored;
      await window.__noiseDesktop?.discardExpiredSession?.(stored.token).catch(() => {});
    }
    desktopLoaded = !!saved;
  }
  if (!saved && !window.__noiseDesktop) {
    const remembered = await loadRememberedSession().catch(() => ({ status: 'none' }));
    if (remembered.status === 'valid') saved = remembered.session;
    else if (remembered.status === 'expired' && !expiredSession) expiredSession = remembered;
  }
  if (expiredSession && navigator.onLine) {
    retireUnusedSession(expiredSession.token, expiredSession.pin);
  }
  if (sessionAttempt !== restoringAt || store) {
    saved = null;
    expiredSession = null;
  } else if (!saved && !expiredSession) {
    if (invitePin !== null) {
      try { saved = await rememberedGuest({ expectedPin: invitePin }); } catch {}
      if (sessionAttempt !== restoringAt || store) saved = null;
    }
  } else if (expiredSession && !saved) {
    // Never fall back to a stale guest account when the active session expired.
    await forgetGuest(null).catch(() => {});
    if (sessionAttempt !== restoringAt || store) expiredSession = null;
  } else if (saved) {
    // Migrate a legacy plaintext guest record only when it belongs to this
    // restored session; discard any stale guest for a different account without
    // overwriting protected storage or Windows DPAPI.
    await migrateLegacyGuest({
      activeToken: saved.token,
      activePin: saved.pin,
      alreadyProtectedToken: desktopLoaded ? saved.token : null,
      discardOtherProtected: desktopLoaded || !!saved.remembered,
    }).catch(() => {});
    if (sessionAttempt !== restoringAt || store) saved = null;
  }
  if (!saved && expiredSession) {
    if (isMacApp()) window.noiseMac.request('sessionExpired').catch(() => {});
    $('login-status').textContent = EXPIRED_SESSION_MESSAGE;
  }
  if (saved?.token && saved?.pin && (invitePin === undefined || invitePin === saved.pin)) {
    // W241: somebody already signed in goes straight in. An invite to a voice
    // room shows Join first: a link never turns on a microphone. A changed key
    // or an unreachable server goes on as any other start, without the room.
    if (pendingRoom != null && invitePage.open && invitePage.pin === saved.pin) {
      const state = await invitePage.settled();
      if (sessionAttempt !== restoringAt || store) return;
      setPendingRoom(null);
      if (state !== 'mismatch' && state !== 'unreachable') {
        invitePage.member(saved.pin, (chosen) => {
          setPendingRoom(chosen, true);
          return enterSaved(saved);
        });
        return;
      }
    }
    await enterSaved(saved);
  }
  async function enterSaved(saved) {
    $('submit-login').disabled = true;
    const attempt = ++sessionAttempt;
    try {
      await connect(saved.token, saved.pin, attempt, () => true, null, null, {
        remember: 'keep',
        createdAt: saved.createdAt ?? null,
        expiresAt: saved.expiresAt ?? null,
        expectedMember: saved.expectedMember,
      });
      if (attempt === sessionAttempt && reloadIntent) void resumeAfterUpdate(reloadIntent);
    } catch (e) {
      if (attempt === sessionAttempt) {
        if (e.message === 'server_identity_changed') {
          await retireChangedPin(saved);
          if (attempt !== sessionAttempt) return;
        } else if (['unauthenticated', 'member_removed', 'session revoked'].includes(e.message)) {
          dropSession(saved.token, { keepIdentity: e.message === 'unauthenticated' });
        }
        const startupMsg = e.message === 'member_removed'
          ? REMOVED
          : saved.remembered && e.message === 'unauthenticated'
            ? (Number.isFinite(saved.expiresAt) && Date.now() >= saved.expiresAt
              ? EXPIRED_SESSION_MESSAGE
              : isMacApp() ? 'Your saved sign-in on this Mac ended. Sign in again.'
              : window.__noiseDesktop ? 'Your saved sign-in on this PC ended. Sign in again.'
                : 'Your saved sign-in on this browser ended. Sign in again.')
            : signInError(e);
        loginScreen(startupMsg);
        $('saved-retry').hidden = e.name !== 'TimeoutError' || joining;
        if (invitePage.link) {
          // The sign-in still counts: Join on the card tries it again.
          invitePage.member(saved.pin, (chosen) => {
            setPendingRoom(chosen, true);
            return enterSaved(saved);
          });
          if (['server_identity_changed', 'unauthenticated', 'member_removed', 'session revoked'].includes(e.message)) invitePage.visitor();
          if (e.message === 'server_identity_changed') invitePage.keyChanged();
          else invitePage.resume();
          invitePage.say(startupMsg);
        }
      }
    } finally {
      $('submit-login').disabled = false;
    }
  }
}
