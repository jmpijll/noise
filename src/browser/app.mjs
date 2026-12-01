import { Settings } from './settings.mjs';
import { NoiseOffline } from '/offline.mjs';
import { RoomMedia, syncRangeFill } from './room-media.mjs';
import { ScreenShare } from './screen-share.mjs';
import { AttachmentList, fileSize } from './attachments.mjs';
import { rememberedGuest, forgetGuest, inviteParts, redeemInvite, makeInvite } from './invites.mjs';

const $ = (id) => document.getElementById(id);
const sessionKey = 'noise.web.session.v1';
const mediaPrefsKey = 'noise.web.media.v1';
// Browser tabs can clone sessionStorage. Each open document owns its own lease.
let presenceClient, pageHidden = false;
const clock = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' });
const dayLabel = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
let store,
  media,
  share,
  channel,
  settings,
  profiles = new Map(),
  members = new Map(),
  lastOnlineMembers = [],
  rosterOpenDesktop = true,
  lastStatusText = '',
  refreshing,
  rosterRequest,
  renderVersion = 0,
  sending = false;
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
$('return-to-voice-btn').onclick = () => {
  if (media?.call) media.openRoom?.(media.call.channel);
};
window.addEventListener('resize', syncRosterVisibility);
window.addEventListener('noise:server-name', () => {
  if (store && channel?.kind === 'text') renderFeed().catch(() => {});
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

function drawOnlineMembers(online, emptyMessage = 'No members online.') {
  const groups = new Map();
  const counts = new Map();
  const myId = settings?.me?.member_id;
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
    row.append(nameEl);
    group.append(row);
  }
  for (const [role, group] of groups) {
    group.querySelector('h3').dataset.count = String(counts.get(role));
  }
  $('roster-count').textContent = online.length ? String(online.length) : '';
  $('server-online-count').textContent = online.length ? (online.length + ' online') : '';
  $('online-members').replaceChildren(...(groups.size ? groups.values() : [element('p', emptyMessage, 'empty')]));
}

function refreshOnline(current) {
  if (!current || current !== store || !navigator.onLine || pageHidden) return;
  const voice = media?.call?.connected ? media.call.channel : null;
  if (rosterRequest?.current === current && rosterRequest.voice === voice) return rosterRequest.task;
  const previous = rosterRequest?.task;
  const request = {current, voice};
  rosterRequest = request;
  request.task = (async () => {
    try {
      await previous;
      if (rosterRequest !== request || current !== store || !navigator.onLine || pageHidden) return;
      presenceClient ??= crypto.randomUUID();
      const {members: online} = await current.host('account', {
        op: 'online_members', client_id: presenceClient, voice_channel: voice,
      });
      if (rosterRequest === request && navigator.onLine) {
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

function post(name, body, time, files, state, memberId) {
  const row = element('article', '', 'post');
  const content = element('div', '', 'post-main');
  const header = element('div', '', 'post-head');
  header.append(element('strong', name, 'post-who'));
  const roleNote = memberId ? roleLabelFor(memberId) : '';
  if (roleNote) header.append(element('span', roleNote, 'post-role-note'));
  header.append(element('small', state || clock.format(time), 'post-time'));
  content.append(header, element('p', body, 'post-text'));
  for (const file of files) content.append(historyFiles.row(file, { pending: !!state }));
  row.append(settings.badge('member', profiles.get(memberId), name), content);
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
  if (!current || selected?.kind !== 'text') {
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
    for (const message of history.messages) {
      maybeDivider(message.created_at_ms);
      rows.push(
        post(
          members.get(message.author_id) || 'Former member',
          message.body,
          message.created_at_ms,
          message.attachments, undefined, message.author_id,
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
  if (channel?.kind === 'text') drafts.set(channel.channel_id, $('message').value);
  channel = next;
  historyFiles.clear();
  drawDraftFiles();
  $('attach').disabled = true;
  const voice = next?.kind === 'voice';
  $('channel-name').textContent = next?.name ?? 'No channels';
  $('channel-symbol').setAttribute('href', voice ? '#i-volume-2' : '#i-hash');
  if (!voice && lastStatusText) $('channel-description').textContent = lastStatusText;
  for (const id of ['feed', 'draft-files', 'compose-form']) $(id).hidden = voice;
  media.selectRoom(voice ? next.channel_id : null);
  $('message').value = drafts.get(next?.channel_id) || '';
  $('message').placeholder = next ? 'Message #' + next.name : 'Write a message';
  for (const button of $('channels').querySelectorAll('button[data-id]')) {
    if (Number(button.dataset.id) === next?.channel_id) button.setAttribute('aria-current', 'page');
    else button.removeAttribute('aria-current');
  }
  syncWorkspaceChrome();
  $('feed').replaceChildren();
  const current = store;
  renderFeed().catch((e) => handleError(e, current));
}
async function refresh() {
  if (!store || refreshing) return refreshing;
  const current = store;
  const task = (async () => {
    try {
      const [{ channels, sections = [] }, directory] = await Promise.all([
        current.host('account', { op: 'list_channels' }),
        current.host('account', { op: 'list_members' }),
        refreshOnline(current),
      ]);
      if (current !== store || !navigator.onLine) return;
      profiles = new Map(directory.members.map((m) => [m.member_id, m]));
      settings.update(channels, sections, directory.members);
      members = new Map(directory.members.map((m) => [m.member_id, m.display_name]));
      const accessible = channels.filter((c) => c.accessible);
      media.retainRooms(accessible.filter((c) => c.kind === 'voice').map((c) => c.channel_id));
      share.retainRooms(accessible.filter((c) => c.kind === 'voice').map((c) => c.channel_id));
      const text = accessible.filter((c) => c.kind === 'text');
      const rooms = accessible.filter(c => c.kind === 'voice');
      const roomNodes = new Map();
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
      ];
      const groups = sectionSpecs.map((section) => {
        const node = element('section', '', 'channel-section');
        if (section.entries.length || section.showEmpty) node.append(element('h2', section.name));
        for (const c of section.entries) {
          const button = element('button', '');
          button.append(settings.badge('channel', c), element('span', c.name, 'channel-name'));
          button.dataset.id = c.channel_id;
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
      const visibleRooms = new Set(rooms.map(c => c.channel_id));
      for (const room of rooms) {
        const group = roomNodes.get(room.channel_id);
        try {
          const presence = await current.host('presence', { channel: room.channel_id });
          if (current !== store || !navigator.onLine) return;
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
            people.append(member);
          }
          if (people.childElementCount) group.append(people);
          media.renderRoom(group, room, presence, members);
          share.renderRoom(group, room, presence);
        } catch (e) {
          if (current !== store || !navigator.onLine) return;
          if (e.message === 'forbidden' || e.message === 'not_found') {
            visibleRooms.delete(room.channel_id); group.remove(); continue;
          }
          if (['unauthenticated','member_removed','signed out'].includes(e.message)) throw e;
          group.querySelector('button').title = 'Presence unavailable';
          media.markRoomUnavailable(room.channel_id);
        }
      }
      if (current !== store || !navigator.onLine) return;
      media.retainRooms([...visibleRooms]); share.retainRooms([...visibleRooms]);
      if (lastOnlineMembers.length) drawOnlineMembers(lastOnlineMembers);
      const focused = document.activeElement?.closest('#channels button');
      const focusedId = focused?.closest('.live-room')?.id;
      $('channels').replaceChildren(...groups);
      if (focusedId) document.getElementById(focusedId)?.querySelector('[data-action="' + focused.dataset.action + '"]')?.focus({preventScroll:true});
      else if (focused?.dataset.id) $('channels').querySelector('[data-id="' + focused.dataset.id + '"]')?.focus({preventScroll:true});
      const selected = accessible.find(c => c.channel_id === channel?.channel_id && (c.kind === 'text' || visibleRooms.has(c.channel_id)));
      if (!selected) selectChannel(text[0] ?? rooms.find(c => visibleRooms.has(c.channel_id)));
      else {
        channel = selected;
        $('channel-name').textContent = selected.name;
        $('channels').querySelector('[data-id="' + selected.channel_id + '"]').setAttribute('aria-current','page');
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
  settings = new Settings(current, who, async () => { await refreshing; if (store === current) await refresh(); },
    media);
  media.openPreferences = () => settings.open('media');
  media.memberBadge = id => settings.badge('member', profiles.get(id), members.get(id) || 'Member');
  media.memberRole = id => roleLabelFor(id);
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
  share = new ScreenShare(current, settings.prefs);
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
  await refresh();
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
  if (channel?.kind !== 'text' || $('attach').disabled) return;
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
    channel?.kind !== 'text' ||
    $('message').disabled ||
    (!files.length && !$('message').value.trim())
  )
    return;
  const current = store,
    selected = channel,
    body = $('message').value;
  sending = $('send').disabled = true;
  try {
    await current.queue(selected.channel_id, body, files);
    if (current !== store) return;
    const remaining = fileDrafts.get(selected.channel_id)?.filter((f) => !files.includes(f));
    if (remaining?.length) fileDrafts.set(selected.channel_id, remaining);
    else fileDrafts.delete(selected.channel_id);
    if (selected.channel_id === channel?.channel_id) {
      if ($('message').value === body) $('message').value = '';
      drawDraftFiles();
    }
    if (drafts.get(selected.channel_id) === body) drafts.delete(selected.channel_id);
    if (navigator.onLine) {
      await refreshing;
      await refresh();
    }
  } catch (err) {
    handleError(err, current);
  } finally {
    sending = false;
    if (store === current) $('send').disabled = $('message').disabled;
  }
};
$('message').onkeydown = (e) => {
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
    e.preventDefault();
    $('compose-form').requestSubmit();
  }
};
$('refresh').onclick = refresh;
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
  if (!store || !navigator.onLine) return;
  if (document.hidden || refreshing) refreshOnline(store);
  else refresh();
}, 10000);
document.addEventListener('visibilitychange', () => {
  if (!document.hidden && store && navigator.onLine) refresh();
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
