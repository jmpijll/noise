import { Settings } from './settings.mjs';
import { NoiseOffline } from '/offline.mjs';
import { RoomMedia, syncRangeFill } from './room-media.mjs';
import { ScreenShare } from './screen-share.mjs';
import { AttachmentList, fileSize } from './attachments.mjs';
import { rememberedGuest, forgetGuest, inviteParts, redeemInvite, makeInvite } from './invites.mjs';
import {
  CustomEmojiCache,
  EMOJI_CATEGORIES,
  QUICK_REACTIONS,
  renderRichBody,
  loadFavoriteGifs,
  saveFavoriteGif,
  removeFavoriteGif,
  uploadSoundboardClip,
  formatDuration,
} from './extras.mjs';

const $ = (id) => document.getElementById(id);
const sessionKey = 'noise.web.session.v1';
const mediaPrefsKey = 'noise.web.media.v1';
// Browser tabs can clone sessionStorage. Each open document owns its own lease.
let presenceClient, pageHidden = false;
const clock = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' });
const dayLabel = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
const joinedDate = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
const rememberedUserVolume = new Map();
let store,
  media,
  share,
  channel,
  settings,
  emojiCache,
  superseded = false,
  eventLoopCancel = null,
  soundboardClips = [],
  dmList = [],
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
  sending = false;
const typingByChannel = new Map();
const unreadChannels = new Set();
const serverSeenGifs = new Map();
const drafts = new Map();
const fileDrafts = new Map(),
  attachmentPolicy = new Map();
const draftFiles = new AttachmentList(),
  historyFiles = new AttachmentList();

function element(tag, text, className) {
  const node = document.createElement(tag);
  node.textContent = text;
  if (className) node.className = className;
  return node;
}
function svgUse(symbol, className = '') {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const use = document.createElementNS(svg.namespaceURI, 'use');
  use.setAttribute('href', '#i-' + symbol);
  svg.setAttribute('aria-hidden', 'true');
  if (className) svg.setAttribute('class', className);
  svg.append(use);
  return svg;
}
function serverName() {
  return $('server-heading')?.textContent?.trim() || $('host-name')?.textContent?.trim() || location.host;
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
function status(text) {
  lastStatusText = text;
  $('channel-description').textContent = text;
}
function loginScreen(message = '') {
  if ($('invite-editor').open) $('invite-editor').close();
  if ($('account-editor').open) $('account-editor').close();
  try { if ($('member-card')?.matches(':popover-open')) $('member-card').hidePopover(); } catch {}
  for (const id of ['emoji-popover', 'gif-popover', 'soundboard-popover']) {
    try { if ($(id)?.matches(':popover-open')) $(id).hidePopover(); } catch {}
  }
  eventLoopCancel?.abort();
  eventLoopCancel = null;
  superseded = false;
  if ($('superseded-banner')) $('superseded-banner').hidden = true;
  emojiCache?.dispose();
  emojiCache = null;
  soundboardClips = [];
  dmList = [];
  replyingTo = null;
  if ($('reply-bar')) $('reply-bar').hidden = true;
  if ($('typing-bar')) $('typing-bar').hidden = true;
  typingByChannel.clear();
  unreadChannels.clear();
  serverSeenGifs.clear();
  $('account-password').value = $('recovery-code').value = '';
  $('share-link').value = '';
  const closingStore = store;
  store = null;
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
  renderVersion++;
  members.clear();
  lastOnlineMembers = [];
  lastStatusText = '';
  drafts.clear();
  fileDrafts.clear();
  attachmentPolicy.clear();
  historyFiles.clear();
  drawDraftFiles();
  for (const id of ['channels', 'feed', 'online-members']) $(id).replaceChildren();
  $('user-name').textContent = $('message').value = '';
  $('user-status').textContent = 'Online';
  $('roster-count').textContent = '';
  $('server-online-count').textContent = '';
  $('crumb-slash').hidden = true;
  $('topbar-room-crumb').hidden = true;
  $('topbar-actions').hidden = true;
  $('topbar-invite').hidden = true;
  $('stage-view-switcher').hidden = true;
  $('return-to-voice-btn').hidden = true;
  $('entry').hidden = false;
  $('panes').hidden = true;
  $('login-status').textContent = message;
  setDrawer();
}
function dropSession(token = store?.token) {
  if (token) forgetGuest(token);
  try {
    sessionStorage.removeItem(sessionKey);
  } catch {}
}
function errorMessage(error) {
  const messages = {
    invalid_credentials: 'Check your username and password.',
    rate_limited: 'Too many attempts. Try again in a few seconds.',
    server_busy: 'The host is busy. Try again shortly.',
    invite_unavailable: 'This invite has expired, was revoked, or has no uses left.',
    server_identity_changed: 'This host’s identity has changed. Check with the host owner.',
  };
  return messages[error.message] || error.message;
}
function handleError(error, current) {
  if (current !== store || current?.closed) return;
  if (
    [
      'unauthenticated',
      'member_removed',
      'sign in again',
      'signed out',
      'session revoked',
    ].includes(error.message)
  ) {
    dropSession();
    loginScreen('Your session has ended. Sign in again.');
  } else
    status(
      navigator.onLine ? errorMessage(error) : 'Offline · Messages stay queued on this device.',
    );
}

function isNarrowRoster() {
  return window.innerWidth <= 1040;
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
    const collapsed = !rosterOpenDesktop || !!media?.theater;
    document.body.dataset.rosterCollapsed = String(collapsed);
    $('people-toggle').classList.toggle('is-active', !collapsed);
    $('people-toggle').setAttribute('aria-pressed', String(!collapsed));
    $('people-toggle').setAttribute('aria-expanded', String(!collapsed));
  }
}

function setDrawer(side) {
  document.body.dataset.navOpen = String(side === 'nav');
  document.body.dataset.peopleOpen = String(side === 'people');
  $('nav-toggle').setAttribute('aria-expanded', String(side === 'nav'));
  $('nav-toggle').hidden = !store;
  syncRosterVisibility();
}
$('nav-toggle').onclick = () => setDrawer(document.body.dataset.navOpen === 'true' ? null : 'nav');
$('nav-close').onclick = () => { setDrawer(); $('nav-toggle').focus(); };
$('people-toggle').onclick = () => {
  if (isNarrowRoster()) {
    const open = document.body.dataset.peopleOpen !== 'true';
    setDrawer(open ? 'people' : null);
    if (open) $('people-close').focus();
  } else if (media?.theater) {
    media.setTheater(false);
    rosterOpenDesktop = true;
    syncRosterVisibility();
  } else {
    rosterOpenDesktop = !rosterOpenDesktop;
    syncRosterVisibility();
  }
};
$('people-close').onclick = () => { setDrawer(); $('people-toggle').focus(); };
$('topbar-invite').onclick = () => $('invite-friend').click();
$('stage-view-grid').onclick = () => media?.setStageView('grid');
$('stage-view-stream').onclick = () => media?.setStageView('stream');
let voiceChatOpen = false;
const voiceChatUnread = new Set();
function channelSupportsChat(ch) { return !!(ch && (ch.kind === 'text' || ch.kind === 'voice')); }
function syncVoiceChatLayout() {
  const voice = channel?.kind === 'voice';
  const toggle = $('voice-chat-toggle');
  const unreadDot = $('voice-chat-unread');
  const panel = $('chat-panel');
  const head = $('voice-chat-head');
  const split = $('stage-split');
  if (voice) {
    if (toggle) {
      toggle.hidden = false;
      toggle.classList.toggle('is-active', voiceChatOpen);
      toggle.setAttribute('aria-pressed', String(voiceChatOpen));
    }
    if (unreadDot) unreadDot.hidden = voiceChatOpen || !voiceChatUnread.has(channel.channel_id);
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
}
function setVoiceChatOpen(open) {
  voiceChatOpen = !!open;
  if (voiceChatOpen && channel?.kind === 'voice') {
    voiceChatUnread.delete(channel.channel_id);
    syncVoiceChatLayout();
    const current = store;
    if (current && navigator.onLine) current.syncOne(channel.channel_id, true).catch(() => {});
    renderFeed().then(() => { if (voiceChatOpen && !$('message').disabled) $('message').focus(); }).catch(() => {});
  } else {
    syncVoiceChatLayout();
  }
}
$('voice-chat-toggle')?.addEventListener('click', () => setVoiceChatOpen(!voiceChatOpen));
$('voice-chat-close')?.addEventListener('click', () => setVoiceChatOpen(false));
$('return-to-voice-btn').onclick = () => {
  if (media?.call) media.openRoom?.(media.call.channel);
};
window.addEventListener('resize', syncRosterVisibility);
window.addEventListener('noise:server-name', () => {
  if (store && channelSupportsChat(channel)) renderFeed().catch(() => {});
});
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && !document.querySelector('dialog[open]')) {
    if (document.body.dataset.peopleOpen === 'true') $('people-toggle').focus();
    if (document.body.dataset.navOpen === 'true') $('nav-toggle').focus();
    setDrawer();
  }
});

function syncWorkspaceChrome() {
  if (!store) return;
  const voice = channel?.kind === 'voice';
  const summary = voice ? media?.stageSummary(channel.channel_id) : null;
  $('topbar-actions').hidden = false;
  $('topbar-invite').hidden = $('invite-friend').hidden;

  // Topbar breadcrumb
  if (channel) {
    $('crumb-slash').hidden = false;
    $('topbar-room-crumb').hidden = false;
    $('crumb-symbol').setAttribute('href', voice ? '#i-volume-2' : '#i-hash');
    $('crumb-name').textContent = summary?.isStreamFocus && summary.watchedNames.length
      ? channel.name + ' · ' + summary.watchedNames.join(', ')
      : channel.name;
  } else {
    $('crumb-slash').hidden = true;
    $('topbar-room-crumb').hidden = true;
  }

  // Stage header icon live tint, voice summary & view switcher
  $('channel-symbol-wrap').classList.toggle('is-live', !!(voice && media?.call?.channel === channel?.channel_id));
  if (voice) {
    if (summary) {
      let sub;
      if (summary.isStreamFocus && summary.watchedNames.length) {
        const watchingLabel = summary.watchedNames.length === 1
          ? 'Watching ' + summary.watchedNames[0]
          : 'Watching ' + summary.watchedNames.length + ' streams';
        sub = watchingLabel + ' · ' + summary.occupantsCount + ' in room';
      } else {
        sub = summary.occupantsCount + ' in room' +
          (summary.liveStreamCount ? ' · ' + (summary.liveStreamCount === 1 ? '1 stream live' : summary.liveStreamCount + ' streams live') : '');
      }
      $('channel-description').textContent = sub;
    }
    const showSwitcher = !!(summary && (summary.liveStreamCount > 0 || summary.hasWatched));
    $('stage-view-switcher').hidden = !showSwitcher;
    if (showSwitcher) {
      $('stage-view-grid').classList.toggle('is-active', !summary.isStreamFocus);
      $('stage-view-grid').setAttribute('aria-selected', String(!summary.isStreamFocus));
      $('stage-view-stream').classList.toggle('is-active', summary.isStreamFocus);
      $('stage-view-stream').setAttribute('aria-selected', String(summary.isStreamFocus));
      $('stage-view-stream').disabled = !summary.hasWatched && !summary.hasPlayableStream;
    }
    $('return-to-voice-btn').hidden = true;
  } else {
    $('stage-view-switcher').hidden = true;
    if (media?.call) {
      $('return-to-voice-btn').hidden = false;
      $('return-to-voice-label').textContent = 'Return to ' + media.call.name;
    } else {
      $('return-to-voice-btn').hidden = true;
    }
  }

  // Self identity strip status
  const me = settings?.me;
  if (me) {
    const role = roleLabelFor(me.member_id, me.rank) || 'Member';
    let activity = navigator.onLine ? 'Online' : 'Offline';
    if (navigator.onLine && media?.call) {
      if (media.deafened) activity = 'Deafened · ' + media.call.name;
      else if (media.call.muted) activity = 'Muted · ' + media.call.name;
      else if (media.call.listening) activity = 'Listening · ' + media.call.name;
      else activity = 'In ' + media.call.name;
    }
    $('user-status').textContent = role + ' · ' + activity;
  }

  // Sync self muted badge on sidebar occupant rows
  if (settings?.me) {
    const selfMuted = !!(media?.call && (media.call.muted || media.deafened));
    for (const row of $('channels').querySelectorAll('.room-member[data-member-id]')) {
      if (Number(row.dataset.memberId) !== settings.me.member_id) continue;
      let icon = row.querySelector('.occupant-muted-icon');
      if (selfMuted && !icon) {
        icon = svgUse(media.deafened ? 'headphone-off' : 'mic-off', 'occupant-muted-icon');
        row.append(icon);
      } else if (!selfMuted && icon) {
        icon.remove();
      } else if (selfMuted && icon) {
        icon.querySelector('use')?.setAttribute('href', media.deafened ? '#i-headphone-off' : '#i-mic-off');
      }
    }
  }
}

// Last rendered roster, so presence ticks and refreshes only rebuild
// #online-members when a row would actually change.
let onlineView = { signature: '', nodes: [] };
function drawOnlineMembers(online, emptyMessage = 'No members online.') {
  const myId = settings?.me?.member_id;
  const signature = JSON.stringify([emptyMessage, myId, online.map((m) => [m, media?.memberVoiceInfo(m.member_id) ?? null])]);
  const root = $('online-members');
  if (signature === onlineView.signature && onlineView.nodes.length &&
      onlineView.nodes.length === root.childElementCount && onlineView.nodes.every((n) => n.parentNode === root)) {
    $('roster-count').textContent = online.length ? String(online.length) : '';
    $('server-online-count').textContent = online.length ? (online.length + ' online') : '';
    return;
  }
  const groups = new Map();
  const counts = new Map();
  for (const member of online) {
    const role = member.role_id ?? member.role_name;
    let group = groups.get(role);
    if (!group) {
      group = element('section', '', 'member-group');
      const heading = element('h3', member.role_name);
      group.append(heading);
      groups.set(role, group);
      counts.set(role, 0);
    }
    counts.set(role, counts.get(role) + 1);
    const row = element('div', '', 'member');
    const avatarWrap = element('span', '', 'member-avatar-wrap');
    avatarWrap.append(settings.badge('member', member), element('span', '', 'member-dot'));
    row.append(avatarWrap);

    const voiceInfo = media?.memberVoiceInfo(member.member_id);
    let activityText = 'Online';
    let trailing = null;
    if (voiceInfo) {
      if (voiceInfo.isStreaming) {
        activityText = 'In ' + voiceInfo.roomName + ' · Streaming';
        trailing = element('span', '', 'member-trailing is-stream');
        trailing.setAttribute('aria-label', 'Streaming');
        trailing.append(svgUse('monitor'));
      } else if (voiceInfo.isDeafened) {
        activityText = 'In ' + voiceInfo.roomName + ' · Deafened';
        trailing = element('span', '', 'member-trailing is-muted');
        trailing.setAttribute('aria-label', 'Deafened');
        trailing.append(svgUse('headphone-off'));
      } else if (voiceInfo.isMuted) {
        activityText = 'In ' + voiceInfo.roomName + ' · Muted';
        trailing = element('span', '', 'member-trailing is-muted');
        trailing.setAttribute('aria-label', 'Muted');
        trailing.append(svgUse('mic-off'));
      } else if (voiceInfo.isListening) {
        activityText = 'In ' + voiceInfo.roomName + ' · Listening';
        trailing = element('span', '', 'member-trailing');
        trailing.setAttribute('aria-label', 'Listening in voice');
        trailing.append(svgUse('headphones'));
      } else {
        activityText = 'In ' + voiceInfo.roomName;
        trailing = element('span', '', 'member-trailing');
        trailing.setAttribute('aria-label', 'In voice');
        trailing.append(svgUse('volume-2'));
      }
    }
    row.append(element('span', activityText, 'member-activity'));
    if (trailing) row.append(trailing);

    // Keep exact display_name as the last child for existing test assertions; CSS grid positions it above activity.
    const nameEl = element('span', member.display_name, 'member-name');
    if (member.member_id === myId) nameEl.dataset.self = 'true';
    row.dataset.memberId = String(member.member_id);
    row.tabIndex = 0;
    row.setAttribute('role', 'button');
    row.setAttribute('aria-label', member.display_name + ' profile');
    row.onclick = (e) => openMemberCard(member.member_id, row, e);
    row.oncontextmenu = (e) => { e.preventDefault(); openMemberCard(member.member_id, row, e); };
    row.onkeydown = (e) => {
      if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openMemberCard(member.member_id, row, e); }
    };
    row.append(nameEl);
    group.append(row);
  }
  for (const [role, group] of groups) {
    group.querySelector('h3').dataset.count = String(counts.get(role));
  }
  $('roster-count').textContent = online.length ? String(online.length) : '';
  $('server-online-count').textContent = online.length ? (online.length + ' online') : '';
  const nodes = groups.size ? [...groups.values()] : [element('p', emptyMessage, 'empty')];
  root.replaceChildren(...nodes);
  onlineView = { signature, nodes };
  media?.applySpeakingClasses?.();
}

function openMemberCard(memberId, anchor, event) {
  const card = $('member-card');
  if (!card || !store || !settings) return;
  const profile = profiles.get(memberId) || lastOnlineMembers.find((m) => m.member_id === memberId);
  const name = profile?.display_name || members.get(memberId);
  if (!name) return;
  const isSelf = memberId === settings.me?.member_id;
  const online = lastOnlineMembers.find((m) => m.member_id === memberId);
  const voiceInfo = media?.memberVoiceInfo(memberId);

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

  let statusText = online ? 'Online' : 'Offline';
  if (voiceInfo) {
    if (voiceInfo.isStreaming) statusText = 'Streaming in ' + voiceInfo.roomName;
    else if (voiceInfo.isDeafened) statusText = 'In ' + voiceInfo.roomName + ' · Deafened';
    else if (voiceInfo.isMuted) statusText = 'In ' + voiceInfo.roomName + ' · Muted';
    else if (voiceInfo.isListening) statusText = 'In ' + voiceInfo.roomName + ' · Listening';
    else statusText = 'In ' + voiceInfo.roomName;
  }
  identity.append(element('span', statusText, 'member-card-status' + (voiceInfo ? ' is-voice' : '')));
  head.append(avatarWrap, identity);

  const badges = element('div', '', 'member-card-roles');
  const rank = profile?.rank || online?.rank;
  if (rank === 'owner') badges.append(element('span', 'Owner', 'member-card-chip is-accent'));
  else if (rank === 'moderator') badges.append(element('span', 'Moderator', 'member-card-chip is-accent'));
  const customRoles = Array.isArray(profile?.roles) ? profile.roles : [];
  for (const r of customRoles) badges.append(element('span', r, 'member-card-chip'));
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

  if (!isSelf && media) {
    const volSection = element('div', '', 'member-card-section member-card-volume');
    const volHead = element('div', '', 'member-card-vol-head');
    const currentVol = media.getUserVolume(memberId);
    const volLabel = element('span', 'User volume · ' + currentVol + '%', 'member-card-vol-label tabular');
    const volControls = element('div', '', 'member-card-vol-actions');
    const muteBtn = element('button', '', 'chrome-btn chrome-icon-btn');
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
    slider.setAttribute('aria-label', 'Volume for ' + name);
    syncRangeFill(slider);

    const syncVolUi = (pct) => {
      slider.value = String(pct);
      syncRangeFill(slider);
      volLabel.textContent = pct === 0 ? 'User volume · Muted' : 'User volume · ' + pct + '%';
      muteBtn.replaceChildren(svgUse(pct === 0 ? 'volume-x' : 'volume-2'));
      muteBtn.title = pct === 0 ? 'Unmute ' + name : 'Mute ' + name;
      muteBtn.setAttribute('aria-label', muteBtn.title);
      muteBtn.classList.toggle('is-danger', pct === 0);
      resetBtn.hidden = pct === 100;
    };
    syncVolUi(currentVol);

    slider.oninput = () => {
      const pct = Number(slider.value);
      if (pct > 0) rememberedUserVolume.set(memberId, pct);
      media.setUserVolume(memberId, pct);
      syncVolUi(pct);
    };
    muteBtn.onclick = () => {
      const nowVol = media.getUserVolume(memberId);
      const next = nowVol === 0 ? (rememberedUserVolume.get(memberId) || 100) : 0;
      if (nowVol > 0) rememberedUserVolume.set(memberId, nowVol);
      media.setUserVolume(memberId, next);
      syncVolUi(next);
    };
    resetBtn.onclick = () => {
      rememberedUserVolume.set(memberId, 100);
      media.setUserVolume(memberId, 100);
      syncVolUi(100);
    };

    volControls.append(resetBtn, muteBtn);
    volHead.append(volLabel, volControls);
    volSection.append(volHead, slider);
    sections.push(volSection);

    const dmActions = element('div', '', 'member-card-actions');
    const msgBtn = element('button', 'Message', 'chrome-btn is-active');
    msgBtn.type = 'button';
    msgBtn.onclick = async () => {
      try { card.hidePopover(); } catch {}
      await openDirectMessage(memberId);
    };
    dmActions.append(msgBtn);
    sections.push(dmActions);
  } else if (isSelf) {
    const actions = element('div', '', 'member-card-actions');
    const edit = element('button', 'Edit profile', 'chrome-btn');
    edit.type = 'button';
    edit.onclick = () => {
      try { card.hidePopover(); } catch {}
      settings.open('profile');
    };
    actions.append(edit);
    sections.push(actions);
  }

  card.dataset.memberId = String(memberId);
  card.replaceChildren(...sections);
  try {
    if (card.matches(':popover-open')) card.hidePopover();
  } catch {}
  card.showPopover();

  const width = card.offsetWidth || 276;
  const height = card.offsetHeight || 220;
  const rect = anchor?.getBoundingClientRect?.();
  let left = event?.clientX ? event.clientX + 10 : rect ? rect.left - width - 10 : 20;
  let top = event?.clientY ? event.clientY - 12 : rect ? rect.top : 60;
  if (rect && !event?.clientX) {
    if (left < 10) left = rect.right + 10;
  }
  left = Math.max(10, Math.min(window.innerWidth - width - 10, left));
  top = Math.max(10, Math.min(window.innerHeight - height - 10, top));
  card.style.left = left + 'px';
  card.style.top = top + 'px';
}

function enterSuperseded() {
  if (superseded) return;
  superseded = true;
  eventLoopCancel?.abort();
  eventLoopCancel = null;
  media?.endCall();
  share?.stop();
  if ($('superseded-banner')) $('superseded-banner').hidden = false;
  status('Active on another device.');
}

async function takeOverHere() {
  const current = store;
  if (!current) return;
  superseded = false;
  if ($('superseded-banner')) $('superseded-banner').hidden = true;
  await refreshOnline(current, true);
  if (store === current && !superseded) {
    startEventLoop(current);
    await refresh();
  }
}

$('takeover-btn')?.addEventListener('click', () => { takeOverHere().catch(() => {}); });

async function openDirectMessage(memberId) {
  const current = store;
  if (!current || superseded) return;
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

function refreshOnline(current, takeover = false) {
  if (!current || current !== store || !navigator.onLine || pageHidden) return;
  if (superseded && !takeover) return;
  const voice = media?.call?.connected ? media.call.channel : null;
  if (!takeover && rosterRequest?.current === current && rosterRequest.voice === voice) return rosterRequest.task;
  const previous = rosterRequest?.task;
  const request = { current, voice, takeover };
  rosterRequest = request;
  request.task = (async () => {
    try {
      await previous;
      if (rosterRequest !== request || current !== store || !navigator.onLine || pageHidden) return;
      presenceClient ??= crypto.randomUUID();
      const res = await current.host('account', {
        op: 'online_members', client_id: presenceClient, voice_channel: voice, takeover,
      });
      if (rosterRequest === request && navigator.onLine) {
        if (res.superseded) {
          enterSuperseded();
          return;
        }
        if (takeover && superseded) {
          superseded = false;
          if ($('superseded-banner')) $('superseded-banner').hidden = true;
        }
        const online = res.members || [];
        lastOnlineMembers = online;
        drawOnlineMembers(online);
        syncWorkspaceChrome();
      }
    } catch (error) {
      if (rosterRequest !== request) return;
      lastOnlineMembers = [];
      drawOnlineMembers([], 'Online members unavailable.');
      handleError(error, current);
    } finally {
      if (rosterRequest === request) rosterRequest = null;
    }
  })();
  return request.task;
}

function setReply(msg) {
  replyingTo = msg ? {
    seq: msg.seq,
    author: members.get(msg.author_id) || 'Member',
    preview: (msg.body || '[attachment]').slice(0, 80),
  } : null;
  const bar = $('reply-bar');
  if (!bar) return;
  if (!replyingTo) {
    bar.hidden = true;
    return;
  }
  $('reply-bar-text').textContent = `Replying to ${replyingTo.author}: ${replyingTo.preview}`;
  bar.hidden = false;
  $('message')?.focus();
}
$('reply-cancel')?.addEventListener('click', () => setReply(null));

function renderTypingBar() {
  const bar = $('typing-bar');
  if (!bar) return;
  if (!channelSupportsChat(channel) || (channel.kind === 'voice' && !voiceChatOpen)) { bar.hidden = true; return; }
  const map = typingByChannel.get(channel.channel_id);
  const nowMs = Date.now();
  const names = [];
  if (map) {
    for (const [id, until] of map) {
      if (until <= nowMs) { map.delete(id); continue; }
      if (id !== settings?.me?.member_id) names.push(members.get(id) || 'Someone');
    }
  }
  if (!names.length) {
    bar.hidden = true;
    bar.textContent = '';
  } else {
    bar.hidden = false;
    bar.textContent = names.length === 1
      ? `${names[0]} is typing…`
      : names.length === 2
        ? `${names[0]} and ${names[1]} are typing…`
        : `${names.slice(0, 2).join(', ')} and ${names.length - 2} more are typing…`;
  }
}

function positionPopover(pop, anchor) {
  try { if (pop.matches(':popover-open')) pop.hidePopover(); } catch {}
  pop.showPopover();
  const w = pop.offsetWidth || 320;
  const h = pop.offsetHeight || 340;
  const r = anchor?.getBoundingClientRect?.();
  let left = r ? r.left : 24;
  let top = r ? r.top - h - 8 : 100;
  if (top < 10 && r) top = r.bottom + 8;
  left = Math.max(10, Math.min(window.innerWidth - w - 10, left));
  top = Math.max(10, Math.min(window.innerHeight - h - 10, top));
  pop.style.left = left + 'px';
  pop.style.top = top + 'px';
}

function openEmojiPicker(anchor, onPick) {
  const pop = $('emoji-popover');
  if (!pop) return;
  const wrap = element('div', '', 'picker-shell');
  const search = document.createElement('input');
  search.type = 'search';
  search.placeholder = 'Search emojis…';
  search.className = 'picker-search';
  const body = element('div', '', 'picker-body');

  const renderGrid = (query = '') => {
    const q = query.trim().toLowerCase();
    body.replaceChildren();
    const custom = (emojiCache?.list || []).filter((e) => !q || e.name.toLowerCase().includes(q));
    if (custom.length) {
      const sec = element('div', '', 'picker-section');
      sec.append(element('h4', 'Server Emojis'));
      const grid = element('div', '', 'emoji-grid');
      for (const em of custom) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'emoji-cell';
        btn.title = ':' + em.name + ':';
        const img = document.createElement('img');
        img.className = 'custom-emoji';
        img.alt = ':' + em.name + ':';
        const url = emojiCache.urls.get(em.hash);
        if (url) img.src = url;
        else emojiCache.ensureUrl(em).then((u) => { if (u) img.src = u; }).catch(() => {});
        btn.append(img);
        btn.onclick = () => {
          try { pop.hidePopover(); } catch {}
          onPick(':' + em.name + ':');
        };
        grid.append(btn);
      }
      sec.append(grid);
      body.append(sec);
    }
    for (const cat of EMOJI_CATEGORIES) {
      const matches = cat.items.filter(([glyph, code]) => !q || code.includes(q) || glyph.includes(q));
      if (!matches.length) continue;
      const sec = element('div', '', 'picker-section');
      sec.append(element('h4', cat.name));
      const grid = element('div', '', 'emoji-grid');
      for (const [glyph, code] of matches) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'emoji-cell';
        btn.textContent = glyph;
        btn.title = ':' + code + ':';
        btn.onclick = () => {
          try { pop.hidePopover(); } catch {}
          onPick(glyph);
        };
        grid.append(btn);
      }
      sec.append(grid);
      body.append(sec);
    }
    if (!body.childElementCount) body.append(element('p', 'No matching emojis.', 'empty'));
  };
  search.oninput = () => renderGrid(search.value);
  renderGrid('');
  wrap.append(search, body);
  pop.replaceChildren(wrap);
  positionPopover(pop, anchor);
  search.focus();
}

function openGifPicker(anchor) {
  const pop = $('gif-popover');
  if (!pop || !store || !channelSupportsChat(channel)) return;
  const current = store;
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
  head.append(search, uploadBtn, uploadInput);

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
    await sendQuickMessage(u);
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
      await sendQuickMessage(item.url);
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

  const renderLocal = (query = '') => {
    const q = query.trim().toLowerCase();
    body.replaceChildren();
    footer.textContent = '';
    const favs = loadFavoriteGifs().filter((g) => !q || g.label.toLowerCase().includes(q) || g.url.toLowerCase().includes(q));
    if (favs.length) {
      const sec = element('div', '', 'picker-section');
      sec.append(element('h4', 'Favorite GIFs'));
      const grid = element('div', '', 'gif-grid');
      for (const item of favs) grid.append(renderTile(item, { removable: true }));
      sec.append(grid);
      body.append(sec);
    }
    const recent = [...serverSeenGifs.entries()]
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
        renderLocal(klipyQuery);
        footer.textContent = 'KLIPY search ready — set NOISE_KLIPY_API_KEY on server to enable';
        return;
      }
      const nextItems = Array.isArray(res.items) ? res.items : [];
      klipyItems = append ? [...klipyItems, ...nextItems] : nextItems;
      klipyPage = res.page || page;
      klipyHasNext = !!res.has_next;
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
    if (activeTab === 'klipy') {
      loadKlipy(search.value, 1, false);
    } else if (activeTab === 'favorites') {
      renderLocal(search.value);
    } else {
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
  if (!current || !channelSupportsChat(selected) || superseded || sending) return;
  try {
    await current.queue(selected.channel_id, text, [], replyingTo ? { reply_to_seq: replyingTo.seq } : {});
    setReply(null);
    if (navigator.onLine) await current.syncOne(selected.channel_id);
  } catch (err) {
    handleError(err, current);
  }
}

async function refreshExtras(current) {
  if (!current || current !== store) return;
  try {
    await emojiCache?.refresh();
    const { clips = [] } = await current.host('account', { op: 'list_soundboard' });
    if (current === store) soundboardClips = Array.isArray(clips) ? clips : [];
  } catch {}
}

async function openSoundboardPopover(anchor) {
  const pop = $('soundboard-popover');
  const current = store;
  const voiceCh = media?.call?.channel;
  if (!pop || !current || !voiceCh) return;
  await refreshExtras(current);
  const wrap = element('div', '', 'picker-shell');
  const head = element('div', '', 'picker-head-row');
  head.append(element('strong', 'Soundboard'));
  const stopBtn = element('button', 'Stop audio', 'chrome-btn');
  stopBtn.type = 'button';
  stopBtn.onclick = async () => {
    try { await current.host('soundboard', { op: 'stop', channel_id: voiceCh }); } catch {}
  };
  const manageBtn = element('button', 'Manage / Upload', 'chrome-btn');
  manageBtn.type = 'button';
  manageBtn.onclick = () => {
    try { pop.hidePopover(); } catch {}
    settings?.open('soundboard');
  };
  head.append(stopBtn, manageBtn);

  const body = element('div', '', 'picker-body');
  if (!soundboardClips.length) {
    body.append(element('p', 'No soundboard clips yet. Click Manage / Upload to add any audio file (no time limit).', 'empty'));
  } else {
    const grid = element('div', '', 'soundboard-grid');
    for (const clip of soundboardClips) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'sb-clip-btn';
      btn.append(
        element('span', clip.emoji || '🔊', 'sb-clip-emoji'),
        element('span', clip.name, 'sb-clip-name'),
        element('small', formatDuration(clip.duration_ms), 'sb-clip-dur tabular'),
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

$('emoji-btn')?.addEventListener('click', (e) => {
  openEmojiPicker(e.currentTarget, (token) => {
    const input = $('message');
    if (!input || input.disabled) return;
    const start = input.selectionStart ?? input.value.length;
    const end = input.selectionEnd ?? input.value.length;
    input.value = input.value.slice(0, start) + token + input.value.slice(end);
    input.selectionStart = input.selectionEnd = start + token.length;
    input.focus();
  });
});
$('gif-btn')?.addEventListener('click', (e) => openGifPicker(e.currentTarget));

// --- Full-size Image & GIF Lightbox with Zoom & Pan ---
const lightboxState = { scale: 1, x: 0, y: 0, dragging: false, startX: 0, startY: 0, originX: 0, originY: 0 };
function applyLightboxTransform() {
  const img = $('lightbox-img');
  const stage = $('lightbox-stage');
  const readout = $('lightbox-zoom-reset');
  if (!img || !stage) return;
  if (lightboxState.scale <= 1.01) { lightboxState.x = 0; lightboxState.y = 0; }
  img.style.transform = `translate3d(${lightboxState.x}px, ${lightboxState.y}px, 0) scale(${lightboxState.scale})`;
  stage.classList.toggle('is-zoomed', lightboxState.scale > 1.01);
  if (readout) readout.textContent = Math.round(lightboxState.scale * 100) + '%';
}
function setLightboxZoom(nextScale) {
  lightboxState.scale = Math.max(0.5, Math.min(5, Math.round(nextScale * 20) / 20));
  applyLightboxTransform();
}
function openImageLightbox({ src, title = 'Image', downloadUrl = null, downloadName = '', external = false } = {}) {
  const dlg = $('image-lightbox');
  const img = $('lightbox-img');
  const dl = $('lightbox-download');
  if (!dlg || !img || !src) return;
  lightboxState.scale = 1;
  lightboxState.x = 0;
  lightboxState.y = 0;
  img.src = src;
  img.alt = title;
  img.referrerPolicy = external ? 'no-referrer' : '';
  $('lightbox-title').textContent = title;
  if (dl) {
    if (downloadUrl) {
      dl.hidden = false;
      dl.href = downloadUrl;
      if (downloadName) { dl.setAttribute('download', downloadName); dl.textContent = 'Download'; }
      else { dl.removeAttribute('download'); dl.textContent = 'Open original'; }
    } else {
      dl.hidden = true;
    }
  }
  applyLightboxTransform();
  if (!dlg.open) dlg.showModal();
  $('lightbox-close')?.focus();
}
(() => {
  const dlg = $('image-lightbox');
  const stage = $('lightbox-stage');
  const img = $('lightbox-img');
  if (!dlg || !stage || !img) return;
  $('lightbox-close')?.addEventListener('click', () => dlg.close());
  $('lightbox-zoom-in')?.addEventListener('click', () => setLightboxZoom(lightboxState.scale * 1.25));
  $('lightbox-zoom-out')?.addEventListener('click', () => setLightboxZoom(lightboxState.scale / 1.25));
  $('lightbox-zoom-reset')?.addEventListener('click', () => setLightboxZoom(1));
  dlg.addEventListener('click', (e) => { if (e.target === dlg || e.target === stage) dlg.close(); });
  dlg.addEventListener('close', () => { img.removeAttribute('src'); });
  dlg.addEventListener('keydown', (e) => {
    if (e.key === '+' || e.key === '=') { e.preventDefault(); setLightboxZoom(lightboxState.scale * 1.25); }
    else if (e.key === '-') { e.preventDefault(); setLightboxZoom(lightboxState.scale / 1.25); }
    else if (e.key === '0') { e.preventDefault(); setLightboxZoom(1); }
  });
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
    if (lightboxState.scale <= 1.01) return;
    e.preventDefault();
    lightboxState.dragging = true;
    lightboxState.startX = e.clientX;
    lightboxState.startY = e.clientY;
    lightboxState.originX = lightboxState.x;
    lightboxState.originY = lightboxState.y;
    img.setPointerCapture?.(e.pointerId);
    stage.classList.add('is-dragging');
  });
  img.addEventListener('pointermove', (e) => {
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
  img.addEventListener('pointerup', endDrag);
  img.addEventListener('pointercancel', endDrag);
})();

function post(name, body, time, files, state, memberId, msg = null, messageBySeq = null) {
  const row = element('article', '', 'post');
  const content = element('div', '', 'post-main');

  if (msg?.reply_to_seq != null) {
    const target = messageBySeq?.get(msg.reply_to_seq);
    const quote = element('div', '', 'post-reply-quote');
    const qWho = target ? (members.get(target.author_id) || 'Former member') : 'Message';
    const qBody = target ? (target.body || '[attachment]').slice(0, 90) : `#${msg.reply_to_seq}`;
    quote.append(svgUse('reply', 'reply-quote-icon'), element('strong', qWho), element('span', qBody));
    content.append(quote);
  }

  const header = element('div', '', 'post-head');
  const whoEl = element('strong', name, 'post-who');
  header.append(whoEl);
  const roleNote = memberId ? roleLabelFor(memberId) : '';
  if (roleNote) header.append(element('span', roleNote, 'post-role-note'));
  header.append(element('small', state || clock.format(time), 'post-time'));
  if (msg?.edited_at_ms) header.append(element('small', '(edited)', 'post-edited'));
  content.append(header);

  // Index GIF URLs seen in server messages for GIF picker reuse
  const gifMatches = typeof body === 'string' ? body.match(/https:\/\/[^\s<>()]+\.gif(?:\?[^\s<>()]*)?/gi) : null;
  if (gifMatches) {
    for (const u of gifMatches) {
      if (!serverSeenGifs.has(u)) {
        const label = u.split('/').pop()?.split('?')[0]?.replace(/\.gif$/i, '') || 'GIF';
        serverSeenGifs.set(u, label);
      }
    }
  }

  const { fragment, hasMention } = renderRichBody(body || '', {
    emojiCache,
    myName: settings?.me?.display_name || '',
    onFavoriteGif: (u) => saveFavoriteGif(u),
    onPreviewImage: openImageLightbox,
  });
  if (hasMention) row.classList.add('is-mention');
  content.append(fragment);

  for (const file of files) content.append(historyFiles.row(file, { pending: !!state, onPreview: openImageLightbox }));

  // Reactions chips
  if (msg && Array.isArray(msg.reactions) && msg.reactions.length) {
    const reactBar = element('div', '', 'post-reactions');
    const myId = settings?.me?.member_id;
    for (const r of msg.reactions) {
      const chip = document.createElement('button');
      chip.type = 'button';
      chip.className = 'reaction-chip' + (Array.isArray(r.member_ids) && r.member_ids.includes(myId) ? ' is-mine' : '');
      chip.append(element('span', r.emoji, 'reaction-glyph'), element('span', String(r.count), 'reaction-count tabular'));
      chip.onclick = async () => {
        const current = store;
        if (!current || !channel) return;
        try {
          await current.host('history', { op: 'toggle_reaction', channel_id: channel.channel_id, message_id: msg.message_id, emoji: r.emoji });
          await current.syncOne(channel.channel_id);
        } catch (err) { handleError(err, current); }
      };
      reactBar.append(chip);
    }
    content.append(reactBar);
  }

  // Hover action bar for committed messages
  if (msg && !state && store) {
    const actions = element('div', '', 'post-actions');
    for (const glyph of QUICK_REACTIONS.slice(0, 3)) {
      const qBtn = element('button', glyph, 'post-action-btn');
      qBtn.type = 'button';
      qBtn.title = 'React ' + glyph;
      qBtn.onclick = async () => {
        const current = store;
        if (!current || !channel) return;
        try {
          await current.host('history', { op: 'toggle_reaction', channel_id: channel.channel_id, message_id: msg.message_id, emoji: glyph });
          await current.syncOne(channel.channel_id);
        } catch (err) { handleError(err, current); }
      };
      actions.append(qBtn);
    }
    const moreReact = element('button', '', 'post-action-btn');
    moreReact.type = 'button';
    moreReact.title = 'Add reaction';
    moreReact.append(svgUse('smile'));
    moreReact.onclick = (e) => openEmojiPicker(e.currentTarget, async (picked) => {
      const current = store;
      if (!current || !channel) return;
      try {
        await current.host('history', { op: 'toggle_reaction', channel_id: channel.channel_id, message_id: msg.message_id, emoji: picked });
        await current.syncOne(channel.channel_id);
      } catch (err) { handleError(err, current); }
    });
    actions.append(moreReact);

    const replyBtn = element('button', '', 'post-action-btn');
    replyBtn.type = 'button';
    replyBtn.title = 'Reply';
    replyBtn.append(svgUse('reply'));
    replyBtn.onclick = () => setReply(msg);
    actions.append(replyBtn);

    const isOwn = msg.author_id === settings?.me?.member_id;
    const isMod = ['owner', 'moderator'].includes(settings?.me?.rank);
    if (isOwn) {
      const editBtn = element('button', '', 'post-action-btn');
      editBtn.type = 'button';
      editBtn.title = 'Edit message';
      editBtn.append(svgUse('edit'));
      editBtn.onclick = () => {
        if (content.querySelector('.inline-edit-form')) return;
        const form = document.createElement('form');
        form.className = 'inline-edit-form';
        const input = document.createElement('input');
        input.value = msg.body || '';
        input.maxLength = 32768;
        const saveBtn = element('button', 'Save', 'chrome-btn is-active');
        saveBtn.type = 'submit';
        const cancelBtn = element('button', 'Cancel', 'chrome-btn');
        cancelBtn.type = 'button';
        cancelBtn.onclick = () => form.remove();
        form.append(input, saveBtn, cancelBtn);
        form.onsubmit = async (ev) => {
          ev.preventDefault();
          const nextBody = input.value;
          if (!nextBody.trim()) return;
          const current = store;
          try {
            await current.host('history', { op: 'edit_message', channel_id: channel.channel_id, message_id: msg.message_id, body: nextBody });
            await current.syncOne(channel.channel_id);
          } catch (err) { handleError(err, current); }
        };
        content.append(form);
        input.focus();
      };
      actions.append(editBtn);
    }
    if (isOwn || isMod) {
      const delBtn = element('button', '', 'post-action-btn is-danger');
      delBtn.type = 'button';
      delBtn.title = 'Delete message';
      delBtn.append(svgUse('trash'));
      delBtn.onclick = async () => {
        const current = store;
        if (!current || !channel) return;
        try {
          await current.host('history', { op: 'delete_message', channel_id: channel.channel_id, message_id: msg.message_id });
          await current.syncOne(channel.channel_id);
        } catch (err) { handleError(err, current); }
      };
      actions.append(delBtn);
    }
    row.append(actions);
  }

  const avatar = settings.badge('member', profiles.get(memberId), name);
  if (memberId && profiles.has(memberId)) {
    whoEl.classList.add('is-clickable');
    avatar.classList.add('is-clickable');
    const inspect = (e) => openMemberCard(memberId, e.currentTarget, e);
    whoEl.onclick = avatar.onclick = inspect;
    whoEl.oncontextmenu = avatar.oncontextmenu = (e) => { e.preventDefault(); inspect(e); };
  }
  row.append(avatar, content);
  return row;
}
function dayStamp(ms) {
  const d = new Date(ms);
  return d.getFullYear() + '-' + d.getMonth() + '-' + d.getDate();
}
function formatDivider(ms) {
  const today = dayStamp(Date.now());
  const prefix = dayStamp(ms) === today ? 'Today' : dayLabel.format(ms);
  return prefix + ' · ' + serverName();
}
async function renderFeed() {
  const version = ++renderVersion,
    current = store,
    selected = channel;
  if (!current || !channelSupportsChat(selected)) {
    $('feed').replaceChildren();
    $('message').disabled = $('send').disabled = true;
    return;
  }
  const [history, outbox] = await Promise.all([
    current.history(selected.channel_id),
    current.outbox(),
  ]);
  if (version !== renderVersion || current !== store) return;
  historyFiles.clear();
  if (history.attachmentPolicy) attachmentPolicy.set(selected.channel_id, history.attachmentPolicy);
  const feed = $('feed'),
    atEnd = feed.scrollHeight - feed.scrollTop - feed.clientHeight < 48;
  const rows = [];
  if (!history.locked) {
    let lastDay = '';
    const maybeDivider = (ms) => {
      if (!ms) return;
      const stamp = dayStamp(ms);
      if (stamp !== lastDay) {
        lastDay = stamp;
        const div = element('div', '', 'date-divider');
        div.append(element('span', formatDivider(ms)));
        rows.push(div);
      }
    };
    const messageBySeq = new Map(history.messages.map((m) => [m.seq, m]));
    for (const message of history.messages) {
      maybeDivider(message.created_at_ms);
      rows.push(
        post(
          members.get(message.author_id) || 'Former member',
          message.body,
          message.created_at_ms,
          message.attachments, undefined, message.author_id, message, messageBySeq,
        ),
      );
    }
    for (const item of outbox.filter((item) => item.c === selected.channel_id)) {
      maybeDivider(item.created);
      const row = post(
        'You',
        item.body,
        item.created,
        item.files,
        {
          pending: 'Queued',
          review: 'Review before sending',
          failed: 'Delivery failed',
          failed_access: 'Access changed',
        }[item.state], settings.me.member_id,
      );
      if (item.state === 'review') {
        const send = element('button', 'Send now');
        send.onclick = () =>
          current
            .flush(item.id)
            .then(refresh)
            .catch((e) => handleError(e, current));
        row.lastChild.append(send);
      }
      rows.push(row);
    }
  }
  feed.replaceChildren(
    ...(rows.length
      ? rows
      : [
          element(
            'p',
            history.locked ? 'Channel history is unavailable.' : 'No messages yet.',
            'empty',
          ),
        ]),
  );
  if (atEnd) feed.scrollTop = feed.scrollHeight;
  $('message').disabled = history.locked || history.sessionLocked;
  $('attach').disabled = $('message').disabled || !history.attachmentPolicy;
  $('send').disabled = $('message').disabled || sending;
}

function selectChannel(next) {
  if (channelSupportsChat(channel)) drafts.set(channel.channel_id, $('message').value);
  channel = next;
  if (next?.channel_id != null) {
    unreadChannels.delete(next.channel_id);
    if (next.kind === 'voice' && voiceChatOpen) voiceChatUnread.delete(next.channel_id);
  }
  setReply(null);
  historyFiles.clear();
  drawDraftFiles();
  $('attach').disabled = true;
  const voice = next?.kind === 'voice';
  $('channel-name').textContent = next?.name ?? 'No channels';
  $('channel-symbol').setAttribute('href', voice ? '#i-volume-2' : next?.isDm ? '#i-at-sign' : '#i-hash');
  if (!voice && lastStatusText) $('channel-description').textContent = lastStatusText;
  syncVoiceChatLayout();
  media.selectRoom(voice ? next.channel_id : null);
  $('message').value = drafts.get(next?.channel_id) || '';
  $('message').placeholder = next ? (next.isDm ? 'Message @' + next.name : 'Message #' + next.name) : 'Write a message';
  for (const button of $('channels').querySelectorAll('button[data-id]')) {
    const id = Number(button.dataset.id);
    if (id === next?.channel_id) {
      button.setAttribute('aria-current', 'page');
      button.classList.remove('has-unread');
    } else button.removeAttribute('aria-current');
  }
  renderTypingBar();
  syncWorkspaceChrome();
  $('feed').replaceChildren();
  const current = store;
  renderFeed().catch((e) => handleError(e, current));
}
async function startEventLoop(current) {
  eventLoopCancel?.abort();
  const ctrl = new AbortController();
  eventLoopCancel = ctrl;
  let seq = 0;
  while (!ctrl.signal.aborted && store === current && !superseded && !pageHidden) {
    if (!navigator.onLine) {
      await new Promise((r) => setTimeout(r, 1500));
      continue;
    }
    try {
      const res = await current.host('events', { op: 'wait', since: seq, timeout_ms: 10000 });
      if (ctrl.signal.aborted || store !== current || superseded) break;
      if (typeof res.seq === 'number') seq = res.seq;
      const events = Array.isArray(res.events) ? res.events : [];
      let needFullRefresh = false;
      const chatChannels = new Set();
      let presenceChanged = false;
      for (const ev of events) {
        if (!ev || typeof ev !== 'object') continue;
        if (ev.kind === 'chat' && typeof ev.channel_id === 'number') {
          chatChannels.add(ev.channel_id);
        } else if (ev.kind === 'presence' || ev.kind === 'soundboard') {
          presenceChanged = true;
        } else if (ev.kind === 'channels' || ev.kind === 'members') {
          needFullRefresh = true;
        } else if (ev.kind === 'typing' && typeof ev.channel_id === 'number' && typeof ev.member_id === 'number') {
          let map = typingByChannel.get(ev.channel_id);
          if (!map) { map = new Map(); typingByChannel.set(ev.channel_id, map); }
          map.set(ev.member_id, Date.now() + 5000);
          if (ev.channel_id === channel?.channel_id) renderTypingBar();
          setTimeout(() => renderTypingBar(), 5100);
        } else if (ev.kind === 'superseded' && ev.member_id === settings?.me?.member_id) {
          refreshOnline(current, false);
        }
      }
      if (needFullRefresh || presenceChanged) {
        refresh();
      } else if (chatChannels.size) {
        for (const chId of chatChannels) {
          if (chId === channel?.channel_id) {
            if (channel.kind === 'voice' && !voiceChatOpen) {
              voiceChatUnread.add(chId);
              syncVoiceChatLayout();
            }
            current.syncOne(chId, true).catch(() => {});
          } else {
            unreadChannels.add(chId);
            voiceChatUnread.add(chId);
            const btn = $('channels')?.querySelector(`button[data-id="${chId}"]`);
            if (btn) btn.classList.add('has-unread');
          }
        }
      }
    } catch (err) {
      if (ctrl.signal.aborted || store !== current) break;
      if (['unauthenticated', 'member_removed', 'session revoked', 'signed out'].includes(err.message)) {
        handleError(err, current);
        break;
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
    return [room.channel_id, rest, tracks.map(({ allocation, ...t }) => t)];
  });
  for (const section of sectionSpecs) for (const c of section.entries) if (c.isDm) people.add(c.peer_id);
  return JSON.stringify({
    me: settings?.me?.member_id,
    selfVoice: media?.call ? [media.call.channel, !!media.call.muted, !!media.deafened] : null,
    sections: sectionSpecs.map((section) => [section.name, section.showEmpty, section.entries.map((c) => [
      c, unreadChannels.has(c.channel_id) && channel?.channel_id !== c.channel_id,
    ])]),
    rooms: roomState,
    people: [...people].sort((a, b) => a - b).map((id) => [id, members.get(id) ?? null, profiles.get(id) ?? null]),
  });
}

async function refresh(takeover = false) {
  if (!store || refreshing || (superseded && !takeover)) return refreshing;
  const current = store;
  const task = (async () => {
    try {
      const [{ channels, sections = [], dms = [] }, directory] = await Promise.all([
        current.host('account', { op: 'list_channels' }),
        current.host('account', { op: 'list_members' }),
        refreshOnline(current, takeover),
      ]);
      if (current !== store || !navigator.onLine || superseded) return;
      profiles = new Map(directory.members.map((m) => [m.member_id, m]));
      settings.update(channels, sections, directory.members);
      members = new Map(directory.members.map((m) => [m.member_id, m.display_name]));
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
      media.retainRooms(accessible.filter((c) => c.kind === 'voice').map((c) => c.channel_id));
      share.retainRooms(accessible.filter((c) => c.kind === 'voice').map((c) => c.channel_id));
      const text = accessible.filter((c) => c.kind === 'text');
      const rooms = accessible.filter(c => c.kind === 'voice');
      const unsectionedText = accessible.filter((c) => (c.section_id ?? null) === null && c.kind === 'text');
      const unsectionedVoice = accessible.filter((c) => (c.section_id ?? null) === null && c.kind === 'voice');
      const sectionSpecs = [
        ...(unsectionedText.length ? [{ name: 'Text', entries: unsectionedText, showEmpty: false }] : []),
        ...(unsectionedVoice.length ? [{ name: 'Voice', entries: unsectionedVoice, showEmpty: false }] : []),
        ...sections.map((s) => ({
          name: s.name,
          entries: accessible.filter((c) => c.section_id === s.section_id),
          showEmpty: true,
        })),
        ...(dmList.length ? [{ name: 'Direct Messages', entries: dmList, showEmpty: false }] : []),
      ];
      // Fetch every room's presence first: when nothing the sidebar shows has
      // changed, the existing #channels DOM is kept as-is so hover states and
      // hover-revealed actions never blink on periodic refreshes.
      const visibleRooms = new Set(rooms.map(c => c.channel_id));
      const presences = new Map();
      for (const room of rooms) {
        try {
          const presence = await current.host('presence', { channel: room.channel_id });
          if (current !== store || !navigator.onLine) return;
          presences.set(room.channel_id, { presence });
        } catch (e) {
          if (current !== store || !navigator.onLine) return;
          if (e.message === 'forbidden' || e.message === 'not_found') {
            visibleRooms.delete(room.channel_id); continue;
          }
          if (['unauthenticated','member_removed','signed out'].includes(e.message)) throw e;
          presences.set(room.channel_id, { unavailable: true });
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
        groups = sectionSpecs.map((section) => {
          const node = element('section', '', 'channel-section');
          if (section.entries.length || section.showEmpty) node.append(element('h2', section.name));
          for (const c of section.entries) {
            if (c.kind === 'voice' && !visibleRooms.has(c.channel_id)) continue;
            const button = element('button', '');
            if (c.isDm) {
              button.className = 'dm-channel';
              button.append(
                settings.badge('member', profiles.get(c.peer_id) || { member_id: c.peer_id, display_name: c.name, avatar_hash: c.peer_avatar_hash }, c.name),
                element('span', c.name, 'channel-name'),
              );
            } else {
              button.append(settings.badge('channel', c), element('span', c.name, 'channel-name'));
            }
            button.dataset.id = c.channel_id;
            if (unreadChannels.has(c.channel_id) && channel?.channel_id !== c.channel_id) {
              button.classList.add('has-unread');
            }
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
              button.onclick = () => { selectChannel(c); setDrawer(); media.join(c.channel_id, settings.prefs.joinMode); };
              group.append(button);
              node.append(group);
              roomNodes.set(c.channel_id, group);
            }
          }
          return node;
        });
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
          const occupants = presence.voice_members ?? presence.members ?? [];
          const videoIds = new Set(
            (presence.tracks || [])
              .filter((t) => t.kind === 'video' && t.rendition_of == null)
              .map((t) => t.member_id),
          );
          if (occupants.length) {
            const roomBtn = group.querySelector('.voice-channel');
            roomBtn.append(element('span', String(occupants.length), 'channel-meta tabular'));
          }
          const people = element('div', '', 'room-members');
          for (const id of occupants) {
            const member = element('span', '', 'room-member');
            member.dataset.memberId = String(id);
            if (media?.speakingMembers?.has(id)) member.classList.add('is-speaking');
            member.append(
              settings.badge('member', profiles.get(id), members.get(id) || 'Member'),
              element('span', members.get(id) || 'Member', 'occupant-name'),
            );
            if (videoIds.has(id)) {
              member.append(element('span', 'Live', 'occupant-live-tag'));
            } else if (id === settings.me.member_id && media?.call && (media.call.muted || media.deafened)) {
              member.append(svgUse(media.deafened ? 'headphone-off' : 'mic-off', 'occupant-muted-icon'));
            }
            member.onclick = () => { selectChannel(room); setDrawer(); };
            member.oncontextmenu = (e) => { e.preventDefault(); openMemberCard(id, member, e); };
            people.append(member);
          }
          if (people.childElementCount) group.append(people);
          media.renderRoom(group, room, presence, members);
          share.renderRoom(group, room, presence);
        }
      }
      if (current !== store || !navigator.onLine) return;
      media.retainRooms([...visibleRooms]); share.retainRooms([...visibleRooms]);
      if (lastOnlineMembers.length) drawOnlineMembers(lastOnlineMembers);
      if (!reuse) {
        const focused = document.activeElement?.closest('#channels button');
        const focusedId = focused?.closest('.live-room')?.id;
        $('channels').replaceChildren(...groups);
        channelsView = { store: current, signature, groups };
        if (focusedId) document.getElementById(focusedId)?.querySelector('[data-action="' + focused.dataset.action + '"]')?.focus({preventScroll:true});
        else if (focused?.dataset.id) $('channels').querySelector('[data-id="' + focused.dataset.id + '"]')?.focus({preventScroll:true});
      }
      const allSelectable = [...accessible, ...dmList];
      const selected = allSelectable.find(c => c.channel_id === channel?.channel_id && (c.kind === 'text' || visibleRooms.has(c.channel_id)));
      if (!selected) selectChannel(text[0] ?? dmList[0] ?? rooms.find(c => visibleRooms.has(c.channel_id)));
      else {
        channel = selected;
        $('channel-name').textContent = selected.name;
        $('channels').querySelector('[data-id="' + selected.channel_id + '"]')?.setAttribute('aria-current','page');
      }
      await current.sync();
      if (current !== store) return;
      await renderFeed();
      const synced = 'Synced ' + clock.format(Date.now());
      if (channel?.kind === 'voice') {
        lastStatusText = synced;
        syncWorkspaceChrome();
      } else {
        status(synced);
        syncWorkspaceChrome();
      }
    } catch (e) {
      handleError(e, current);
    }
  })();
  refreshing = task;
  try {
    await task;
  } finally {
    if (refreshing === task) refreshing = null;
  }
}

async function connect(token, pin) {
  const current = await NoiseOffline.open(token, { autoSync: false, serverPin: pin });
  let who;
  try {
    who = await current.host('account', { op: 'whoami' });
  } catch (e) {
    current.close();
    throw e;
  }
  store = current;
  media = new RoomMedia(current, who.member_id, $('room-media'), (e) => handleError(e, current));
  emojiCache = new CustomEmojiCache(current);
  settings = new Settings(current, who, async () => { await refreshing; if (store === current) await refresh(); },
    media);
  settings.onExtrasChanged = async () => {
    await refreshExtras(current);
    if (store === current) renderFeed().catch(() => {});
  };
  media.openPreferences = () => settings.open('media');
  media.onOpenSoundboard = (btn) => { openSoundboardPopover(btn).catch(() => {}); };
  media.onBeforeJoin = () => { if (store === current) refreshOnline(current, true); };
  media.memberBadge = id => settings.badge('member', profiles.get(id), members.get(id) || 'Member');
  media.memberRole = id => roleLabelFor(id);
  media.onInspectMember = (id, el, e) => openMemberCard(id, el, e);
  media.serverName = serverName;
  media.openRoom = id => {
    const room = settings.channels.find(c => c.channel_id === id && c.accessible);
    if (room) { selectChannel(room); setDrawer(); }
  };
  media.onStateChange = () => {
    if (store !== current) return;
    if (lastOnlineMembers.length && navigator.onLine) drawOnlineMembers(lastOnlineMembers);
    syncWorkspaceChrome();
  };
  media.onTheaterChange = () => {
    if (store === current) syncRosterVisibility();
  };
  media.onGameVolumeChange = (pct) => {
    if (!settings) return;
    settings.prefs.gameVolume = pct;
    try { localStorage.setItem(mediaPrefsKey, JSON.stringify(settings.prefs)); } catch {}
    const slider = $('game-volume');
    if (slider) {
      slider.value = String(pct);
      syncRangeFill(slider);
    }
    const label = $('game-volume-label');
    if (label) label.textContent = 'Game audio volume · ' + pct + '%';
    media.setVolumes(settings.prefs);
  };
  media.onRoomChange = async () => {
    await refreshOnline(current);
    await refreshing;
    if (store === current && navigator.onLine && !pageHidden) refresh();
  };
  media.setVolumes(settings.prefs);
  share = new ScreenShare(current, settings.prefs, () => ({ pin: current.pin, session: token }));
  share.onStateChange = () => {
    if (store === current) {
      media.drawStage();
      media.onStateChange?.();
    }
  };
  media.screenShare = share;
  try {
    sessionStorage.setItem(sessionKey, JSON.stringify({ token, pin: current.pin }));
  } catch {}
  current.addEventListener('change', () => {
    if (store === current) renderFeed().catch((e) => handleError(e, current));
  });
  $('user-name').textContent = who.display_name;
  $('invite-friend').hidden = !who.username && who.rank !== 'owner';
  $('topbar-invite').hidden = $('invite-friend').hidden;
  $('topbar-actions').hidden = false;
  $('create-account').hidden = !!who.username;
  $('entry').hidden = true;
  $('panes').hidden = false;
  $('password').value = '';
  $('invite-link').value = '';
  setDrawer();
  syncWorkspaceChrome();
  status('Loading channels…');
  await refreshExtras(current);
  await refresh(true);
  if (store === current && !superseded) startEventLoop(current);
}
let joining = false;
function entryMode(guest) {
  joining = guest;
  $('account-fields').disabled = $('account-fields').hidden = guest;
  $('guest-fields').disabled = $('guest-fields').hidden = !guest;
  $('entry-title').textContent = guest ? 'Join this Noise host' : 'Sign in to Noise';
  $('entry-note').textContent = guest
    ? 'Your guest membership is saved in this browser.'
    : 'Use your account on this host.';
  $('submit-login').textContent = guest ? 'Join' : 'Sign in';
  $('entry-mode').textContent = guest ? 'Sign in with an account' : 'Join with an invite';
  $('login-status').textContent = '';
}
$('entry-mode').onclick = () => {
  entryMode(!joining);
  $(joining ? 'invite-link' : 'username').focus();
};
$('login').onsubmit = async (e) => {
  e.preventDefault();
  if ($('submit-login').disabled) return;
  $('entry-mode').disabled = $('submit-login').disabled = true;
  $('login-status').textContent = joining ? 'Joining…' : 'Signing in…';
  try {
    if (joining) {
      const { token, pin } = await redeemInvite(
        $('invite-link').value,
        $('display-name').value.trim(),
      );
      await connect(token, pin);
      return;
    }
    const response = await fetch('/api/v1/request', {
      method: 'POST',
      credentials: 'omit',
      redirect: 'error',
      signal: AbortSignal.timeout(15000),
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        request: {
          area: 'account',
          command: {
            op: 'sign_in',
            username: $('username').value.trim(),
            password: $('password').value,
          },
        },
      }),
    });
    const data = await response.json();
    if (!data.ok) throw Error(data.error);
    await connect(data.result.token, data.result.server_pin);
  } catch (err) {
    $('login-status').textContent = errorMessage(err);
  } finally {
    $('entry-mode').disabled = $('submit-login').disabled = false;
  }
};
$('invite-friend').onclick = () => {
  const date = new Date(Date.now() + 86400000);
  date.setMinutes(date.getMinutes() - date.getTimezoneOffset());
  $('invite-expiry').value = date.toISOString().slice(0, 16);
  $('invite-uses').value = '1';
  $('share-link').value = $('invite-status').textContent = '';
  $('share-link-field').hidden = $('copy-invite').hidden = true;
  $('invite-editor').showModal();
};
$('close-invite').onclick = () => $('invite-editor').close();
$('create-account').onclick = () => {
  $('account-form').reset();
  $('account-form').hidden = false;
  $('recovery-field').hidden = true;
  $('account-status').textContent = '';
  $('account-editor').showModal();
};
$('account-close').onclick = () => $('account-editor').close();
$('account-editor').addEventListener('cancel', (e) => {
  if ($('account-submit').disabled) e.preventDefault();
});
$('account-editor').addEventListener('close', () => {
  $('account-password').value = $('recovery-code').value = '';
});
$('account-form').onsubmit = async (e) => {
  e.preventDefault();
  const current = store;
  $('account-close').disabled = $('account-submit').disabled = true;
  try {
    const result = await current.host('account', {
      op: 'upgrade',
      username: $('account-username').value.trim(),
      password: $('account-password').value,
    });
    if (store !== current || !$('account-editor').open) return;
    $('account-password').value = '';
    $('account-form').hidden = true;
    $('account-status').textContent = 'Your account is ready. Store this code before closing.';
    $('recovery-code').value = result.recovery_code;
    $('recovery-field').hidden = $('invite-friend').hidden = $('topbar-invite').hidden = false;
    $('create-account').hidden = true;
  } catch (e) {
    $('account-status').textContent = errorMessage(e);
  } finally {
    $('account-close').disabled = $('account-submit').disabled = false;
  }
};
$('invite-editor').addEventListener('close', () => {
  $('share-link').value = '';
});
$('invite-form').onsubmit = async (e) => {
  e.preventDefault();
  const current = store;
  $('make-invite').disabled = true;
  try {
    const link = await makeInvite(current, $('invite-expiry').value, $('invite-uses').value);
    if (store !== current || !$('invite-editor').open) return;
    $('share-link').value = link;
    $('share-link-field').hidden = $('copy-invite').hidden = false;
    $('invite-status').textContent = 'Link created.';
  } catch (e) {
    $('invite-status').textContent = errorMessage(e);
  } finally {
    $('make-invite').disabled = false;
  }
};
$('copy-invite').onclick = async () => {
  try {
    await navigator.clipboard.writeText($('share-link').value);
    $('invite-status').textContent = 'Link copied.';
  } catch {
    $('share-link').select();
    $('invite-status').textContent = 'Copy the selected link.';
  }
};
function drawDraftFiles() {
  draftFiles.clear();
  const files = fileDrafts.get(channel?.channel_id) || [];
  $('draft-files').replaceChildren(
    ...files.map((file) =>
      draftFiles.row(file, {
        pending: true,
        remove: () => {
          fileDrafts.set(
            channel.channel_id,
            files.filter((f) => f !== file),
          );
          drawDraftFiles();
        },
      }),
    ),
  );
}
function addFiles(selectedFiles) {
  if (!channelSupportsChat(channel) || $('attach').disabled) return;
  const policy = attachmentPolicy.get(channel.channel_id);
  const files = [...(fileDrafts.get(channel.channel_id) || []), ...selectedFiles];
  const oversized = files.find((f) => f.size > policy.bytes);
  if (oversized) { status(oversized.name + ' exceeds the ' + fileSize(policy.bytes) + ' per-file limit.'); return; }
  if (files.some((f) => !f.size)) { status('Empty files cannot be attached.'); return; }
  if (files.length > policy.count) { status('Choose up to ' + policy.count + ' attachments per message.'); return; }
  fileDrafts.set(channel.channel_id, files);
  drawDraftFiles();
}
$('attach').onclick = () => $('attach-files').click();
$('attach-files').onchange = (e) => {
  addFiles(e.target.files);
  e.target.value = '';
};
$('message').onpaste = (e) => {
  if (e.clipboardData?.files.length) {
    e.preventDefault();
    addFiles(e.clipboardData.files);
  }
};
const conversation = document.querySelector('.conversation');
conversation.ondragover = (e) => {
  if (e.dataTransfer.types.includes('Files')) e.preventDefault();
};
conversation.ondrop = (e) => {
  if (e.dataTransfer.files.length) {
    e.preventDefault();
    addFiles(e.dataTransfer.files);
  }
};
$('compose-form').onsubmit = async (e) => {
  e.preventDefault();
  const files = fileDrafts.get(channel?.channel_id) || [];
  if (
    sending ||
    !store ||
    !channelSupportsChat(channel) ||
    $('message').disabled ||
    (!files.length && !$('message').value.trim())
  )
    return;
  const current = store,
    selected = channel,
    body = $('message').value;
  sending = $('send').disabled = true;
  try {
    await current.queue(selected.channel_id, body, files, replyingTo ? { reply_to_seq: replyingTo.seq } : {});
    if (current !== store) return;
    setReply(null);
    const remaining = fileDrafts.get(selected.channel_id)?.filter((f) => !files.includes(f));
    if (remaining?.length) fileDrafts.set(selected.channel_id, remaining);
    else fileDrafts.delete(selected.channel_id);
    if (selected.channel_id === channel?.channel_id) {
      if ($('message').value === body) $('message').value = '';
      drawDraftFiles();
    }
    if (drafts.get(selected.channel_id) === body) drafts.delete(selected.channel_id);
    if (navigator.onLine) {
      await current.syncOne(selected.channel_id, true);
    }
  } catch (err) {
    handleError(err, current);
  } finally {
    sending = false;
    if (store === current) $('send').disabled = $('message').disabled;
  }
};
$('message').oninput = () => {
  const nowMs = Date.now();
  if (store && channelSupportsChat(channel) && !superseded && navigator.onLine && nowMs - lastTypingSent > 3000) {
    lastTypingSent = nowMs;
    store.host('typing', { op: 'set', channel_id: channel.channel_id }).catch(() => {});
  }
};
$('message').onkeydown = (e) => {
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
    e.preventDefault();
    $('compose-form').requestSubmit();
  }
};
$('refresh').onclick = refresh;
// Noise for Windows (WebView2) injects `window.__noiseDesktop`; browsers see none of this.
if (window.__noiseDesktop) {
  const openLauncher = () => {
    try { $('server-menu')?.hidePopover?.(); } catch {}
    try { Promise.resolve(window.__noiseDesktop.openLauncher?.()).catch(() => {}); } catch {}
  };
  for (const id of ['topbar-switch-server', 'desktop-switch-server']) {
    const control = $(id);
    if (!control) continue;
    control.hidden = false;
    control.onclick = openLauncher;
  }
}
$('logout').onclick = async () => {
  const current = store;
  if (!current) return;
  $('logout').disabled = true;
  try {
    const pending = await current.pauseSignOut();
    if (
      pending.length &&
      !confirm('Sign out and remove ' + pending.length + ' queued message(s) from this device?')
    ) {
      await current.pauseSignOut(false);
      return;
    }
    const token = current.token;
    const result = await current.confirmSignOut();
    dropSession(token);
    loginScreen(
      result.remoteRevoked ? '' : 'Signed out on this device. The host could not confirm sign-out.',
    );
  } catch (e) {
    handleError(e, current);
  } finally {
    $('logout').disabled = false;
  }
};
window.addEventListener('online', refresh);
window.addEventListener('pagehide', () => {
  pageHidden = true;
  const current = store;
  if (!current || !presenceClient) return;
  const leave = () => {
    if (pageHidden && current === store) current.leaveWorkspace(presenceClient).catch(() => {});
  };
  if (rosterRequest) rosterRequest.task.then(leave);
  else leave();
});
window.addEventListener('pageshow', () => {
  if (pageHidden) { pageHidden = false; refresh(); }
});
window.addEventListener('offline', () => {
  media?.reset();
  share?.stop();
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
      group.replaceChildren(join);
    }
    status('Offline · Messages stay queued on this device.');
    syncWorkspaceChrome();
  }
});
setInterval(() => {
  if (!store || !navigator.onLine || superseded) return;
  if (document.hidden || refreshing) refreshOnline(store, false);
  else refresh(false);
}, 20000);
document.addEventListener('visibilitychange', () => {
  if (!document.hidden && store && navigator.onLine && !superseded) {
    refresh(false);
    if (!eventLoopCancel) startEventLoop(store);
  }
});
if (!$('host-name').textContent) $('host-name').textContent = $('server-heading')?.textContent || location.host;
loginScreen();
function readInviteFromLocation() {
  if (!location.hash) return;
  const link = location.href;
  history.replaceState(null, '', location.pathname);
  if (!store) {
    $('invite-link').value = link;
    entryMode(true);
  }
  try {
    const { pin } = inviteParts(link);
    if (store)
      status(
        pin === store.pin
          ? 'You are already connected to this host.'
          : 'The invite fingerprint differs from the connected host.',
      );
    return pin;
  } catch (e) {
    if (store) status(errorMessage(e));
    else $('login-status').textContent = errorMessage(e);
    return null;
  }
}
const invitePin = readInviteFromLocation();
window.addEventListener('hashchange', readInviteFromLocation);
if (!window.isSecureContext || !navigator.locks || !window.indexedDB) {
  $('login-status').textContent = 'Open this host over HTTPS or loopback to use chat.';
  $('submit-login').disabled = true;
} else {
  let saved;
  try {
    saved = JSON.parse(sessionStorage.getItem(sessionKey)) ?? rememberedGuest();
  } catch {}
  if (saved?.token && saved?.pin && (invitePin === undefined || invitePin === saved.pin)) {
    $('submit-login').disabled = true;
    try {
      await connect(saved.token, saved.pin);
    } catch (e) {
      if (['unauthenticated', 'member_removed', 'session revoked'].includes(e.message))
        dropSession(saved.token);
      loginScreen(errorMessage(e));
    } finally {
      $('submit-login').disabled = false;
    }
  }
}
