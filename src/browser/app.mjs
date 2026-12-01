import { Settings } from './settings.mjs';
import { NoiseOffline } from '/offline.mjs';
import { RoomMedia } from './room-media.mjs';
import { ScreenShare } from './screen-share.mjs';
import { AttachmentList, fileSize } from './attachments.mjs';
import { rememberedGuest, forgetGuest, inviteParts, redeemInvite, makeInvite } from './invites.mjs';

const $ = (id) => document.getElementById(id);
const sessionKey = 'noise.web.session.v1';
const clock = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' });
let store,
  media,
  share,
  channel,
  settings,
  profiles = new Map(),
  members = new Map(),
  refreshing,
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
function status(text) {
  $('channel-description').textContent = text;
}
function loginScreen(message = '') {
  if ($('invite-editor').open) $('invite-editor').close();
  if ($('account-editor').open) $('account-editor').close();
  $('account-password').value = $('recovery-code').value = '';
  $('share-link').value = '';
  settings?.close();
  settings = null;
  profiles.clear();
  media?.close();
  share?.close();
  share = null;
  media = null;
  store?.close();
  store = channel = refreshing = null;
  renderVersion++;
  members.clear();
  drafts.clear();
  fileDrafts.clear();
  attachmentPolicy.clear();
  historyFiles.clear();
  drawDraftFiles();
  for (const id of ['channels', 'rooms', 'feed']) $(id).replaceChildren();
  $('user-name').textContent = $('message').value = '';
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

function setDrawer(side) {
  for (const [name, toggle] of [
    ['nav', 'nav-toggle'],
    ['people', 'people-toggle'],
  ]) {
    const active = name === side;
    document.body.dataset[name + 'Open'] = String(active);
    $(toggle).setAttribute('aria-expanded', String(active));
    $(toggle).hidden = !store;
  }
}
for (const [side, toggle, close] of [
  ['nav', 'nav-toggle', 'nav-close'],
  ['people', 'people-toggle', 'people-close'],
]) {
  $(toggle).onclick = () =>
    setDrawer(document.body.dataset[side + 'Open'] === 'true' ? null : side);
  $(close).onclick = () => {
    setDrawer();
    $(toggle).focus();
  };
}
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && !$('theme-editor').open) setDrawer();
});

function post(name, body, time, files, state, memberId) {
  const row = element('article', '', 'post');
  const content = element('div', '', 'post-main');
  const header = element('div', '', 'post-head');
  header.append(
    element('strong', name, 'post-who'),
    element('small', state || clock.format(time), 'post-time'),
  );
  content.append(header, element('p', body, 'post-text'));
  for (const file of files) content.append(historyFiles.row(file, { pending: !!state }));
  row.append(settings.badge('member', profiles.get(memberId), name), content);
  return row;
}
async function renderFeed() {
  const version = ++renderVersion,
    current = store,
    selected = channel;
  if (!current || !selected) {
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
    for (const message of history.messages) {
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
  if (channel) drafts.set(channel.channel_id, $('message').value);
  channel = next;
  historyFiles.clear();
  drawDraftFiles();
  $('attach').disabled = true;
  $('channel-name').textContent = next?.name ?? 'No text channels';
  $('message').value = drafts.get(next?.channel_id) || '';
  $('message').placeholder = next ? 'Message #' + next.name : 'Write a message';
  for (const button of $('channels').querySelectorAll('button[data-id]')) {
    if (Number(button.dataset.id) === next?.channel_id) button.setAttribute('aria-current', 'page');
    else button.removeAttribute('aria-current');
  }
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
      ]);
      if (current !== store) return;
      profiles = new Map(directory.members.map((m) => [m.member_id, m]));
      settings.update(channels, sections, directory.members);
      members = new Map(directory.members.map((m) => [m.member_id, m.display_name]));
      const accessible = channels.filter((c) => c.accessible);
      media.retainRooms(accessible.filter((c) => c.kind === 'voice').map((c) => c.channel_id));
      share.retainRooms(accessible.filter((c) => c.kind === 'voice').map((c) => c.channel_id));
      const text = accessible.filter((c) => c.kind === 'text');
      const groups = [{ section_id: null, name: 'Channels' }, ...sections].map((section) => {
        const node = element('section', '', 'channel-section');
        if (section.section_id != null || sections.length) node.append(element('h2', section.name));
        const entries = accessible.filter((c) => (c.section_id ?? null) === section.section_id);
        for (const c of entries) {
          const button = element('button', '');
          button.append(settings.badge('channel', c), element('span', c.name));
          if (c.kind === 'text') {
            button.dataset.id = c.channel_id;
            button.onclick = () => { selectChannel(c); setDrawer(); };
          } else {
            button.onclick = () => {
              setDrawer('people');
              const card = document.getElementById('voice-room-' + c.channel_id);
              card?.scrollIntoView({ block: 'nearest' });
              card?.focus({ preventScroll: true });
            };
          }
          node.append(button);
        }
        return entries.length || section.section_id != null ? node : null;
      }).filter(Boolean);
      $('channels').replaceChildren(...groups);
      if (!channel || !text.some((c) => c.channel_id === channel.channel_id))
        selectChannel(text[0]);
      else
        $('channels')
          .querySelector('[data-id="' + channel.channel_id + '"]')
          .setAttribute('aria-current', 'page');
      await current.sync();
      if (current !== store) return;
      await renderFeed();
      const rooms = [];
      const visibleRooms = new Set(
        accessible.filter((c) => c.kind === 'voice').map((c) => c.channel_id),
      );
      for (const room of accessible.filter((c) => c.kind === 'voice')) {
        const group = element('section', '', 'live-room');
        group.id = 'voice-room-' + room.channel_id;
        group.tabIndex = -1;
        const heading = element('h2', '');
        heading.append(settings.badge('channel', room), element('span', room.name));
        group.append(heading);
        try {
          const presence = await current.host('presence', { channel: room.channel_id });
          if (current !== store) return;
          const people = element('div', '', 'room-members');
          if (!presence.members.length) people.append(element('p', 'Nobody in voice'));
          for (const id of presence.members) {
            const member = element('span', '', 'room-member');
            member.append(settings.badge('member', profiles.get(id)), element('span', members.get(id) || 'Member'));
            people.append(member);
          }
          group.append(people);
          media.renderRoom(group, room, presence, members);
          share.renderRoom(group, room, presence);
        } catch (e) {
          if (e.message === 'forbidden' || e.message === 'not_found') {
            visibleRooms.delete(room.channel_id);
            continue;
          }
          if (['unauthenticated', 'member_removed', 'signed out'].includes(e.message)) throw e;
          group.append(element('p', 'Presence unavailable'));
        }
        rooms.push(group);
      }
      if (current !== store) return;
      media.retainRooms([...visibleRooms]);
      share.retainRooms([...visibleRooms]);
      $('rooms').replaceChildren(
        ...(rooms.length ? rooms : [element('p', 'No voice rooms available.', 'empty')]),
      );
      status('Synced ' + clock.format(Date.now()));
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
  media.setVolumes(settings.prefs);
  share = new ScreenShare(current, settings.prefs);
  try {
    sessionStorage.setItem(sessionKey, JSON.stringify({ token, pin: current.pin }));
  } catch {}
  current.addEventListener('change', () => {
    if (store === current) renderFeed().catch((e) => handleError(e, current));
  });
  $('user-name').textContent = who.display_name;
  $('invite-friend').hidden = !who.username && who.rank !== 'owner';
  $('create-account').hidden = !!who.username;
  $('entry').hidden = true;
  $('panes').hidden = false;
  $('password').value = '';
  $('invite-link').value = '';
  setDrawer();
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
    $('recovery-field').hidden = $('invite-friend').hidden = false;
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
  if (!channel || $('attach').disabled) return;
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
    !channel ||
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
window.addEventListener('offline', () => {
  media?.reset();
  share?.stop();
  if (store) status('Offline · Messages stay queued on this device.');
});
setInterval(() => {
  if (store && navigator.onLine && !document.hidden) refresh();
}, 10000);
$('host-name').textContent = location.host;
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
