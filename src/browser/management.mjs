// Roles, permissions, moderation, voice invites and channel management
// (rc.4 package D). The host side is docs/backend.md "Roles, permissions,
// moderation, voice invites, and channel management (rc.4)". This module
// keeps the signed-in member's effective permissions (my_permissions), draws
// the Roles & permissions and Bans pages of Settings, the channel and section
// Permissions dialog, the moderation actions and dialogs, the voice invite
// picker and the invitee's card, and the channel list's management
// (create, rename, topic, icon, move, reorder by drag and by keyboard,
// delete). app.mjs wires it to the page (createManagement's context).
//
// Rules it follows everywhere: a control the member cannot use stays visible
// but disabled, with the reason in its tooltip (never just missing), and the
// host's refusal shows inline where the action was asked for.
import { icon } from './icons.mjs';
import { appendToast } from './streaming.mjs';
import { textElIf as el, hintTitle, dateTime, settingInfo } from './dom.mjs';
import { keyLabel } from './shortcuts.mjs';

const $ = (id) => document.getElementById(id);

// The host's canonical order (src/accounts/permissions.rs).
export const PERMS = ['view_channels', 'send_messages', 'connect_voice', 'speak', 'stream', 'manage_messages',
  'manage_channels', 'manage_roles', 'manage_invites', 'kick_members', 'ban_members', 'move_members',
  'mute_members', 'manage_expressions', 'manage_server', 'administrator', 'create_invites', 'create_expressions'];
// The ones a channel or section override can allow or deny.
export const CHANNEL_PERMS = ['view_channels', 'send_messages', 'connect_voice', 'speak', 'stream', 'manage_messages'];
export const PERM_INFO = {
  view_channels: ['View channels', 'See channels and read their history.'],
  send_messages: ['Send messages', 'Post, react, upload files and show typing in chat.'],
  connect_voice: ['Connect to voice', 'Join voice channels and watch streams there.'],
  speak: ['Speak', 'Talk in voice and play soundboard clips.'],
  stream: ['Go live', 'Share a screen or a game in voice.'],
  manage_messages: ['Manage messages', 'Delete and pin other people’s messages.'],
  manage_channels: ['Manage channels', 'Create, edit, reorder and delete channels and sections, and set their permissions.'],
  manage_roles: ['Manage roles', 'Create and edit roles below their own, and give them to members.'],
  create_invites: ['Create invites', 'Make invite links to bring new people in.'],
  manage_invites: ['Manage invites', 'Create invite links, and see and revoke everyone’s.'],
  kick_members: ['Kick members', 'Remove members below them. They can rejoin with a new invite.'],
  ban_members: ['Ban members', 'Remove members below them and keep them out until unbanned.'],
  move_members: ['Move members', 'Move members below them to another voice channel, or disconnect them.'],
  mute_members: ['Mute members', 'Server-mute members below them in voice.'],
  create_expressions: ['Add emoji & sounds', 'Upload custom emoji and soundboard clips.'],
  manage_expressions: ['Manage emoji & sounds', 'Upload and delete custom emoji and soundboard clips.'],
  manage_server: ['Manage server', 'Change the server’s name, icon and profile.'],
  administrator: ['Administrator', 'Every permission in every channel, whatever the overrides say. Grant with care.'],
};
export const PERM_GROUPS = [
  ['General', ['view_channels', 'send_messages', 'create_invites', 'manage_invites', 'create_expressions', 'manage_expressions']],
  ['Channels', ['manage_channels', 'manage_messages']],
  ['Voice', ['connect_voice', 'speak', 'stream']],
  ['Moderation', ['kick_members', 'ban_members', 'move_members', 'mute_members']],
  ['Admin', ['manage_roles', 'manage_server', 'administrator']],
];
// Until my_permissions is in (startup, the offline view): what the member's
// rank allows.
const RANK_PERMS = {
  member: ['view_channels', 'send_messages', 'connect_voice', 'speak', 'stream'],
  moderator: ['view_channels', 'send_messages', 'connect_voice', 'speak', 'stream', 'manage_messages', 'manage_invites',
    'kick_members', 'ban_members', 'move_members', 'mute_members', 'manage_expressions', 'create_invites', 'create_expressions'],
};
export const PICK_COLORS = ['#e5484d', '#f76b15', '#ffc53d', '#46a758', '#12a594', '#0090ff', '#6e56cf', '#d6409f', '#8d8d8d'];

// What the host's refusals mean to the person who asked.
const ERRORS = {
  forbidden: 'You don’t have permission to do that, or their highest role isn’t below yours.',
  not_found: 'That no longer exists. The list has been refreshed.',
  banned: 'This account is banned from this server.',
  server_busy: 'The server is busy. Try again in a moment.',
  insufficient_space: 'The server has no space for a new message.',
  'conflict:role_exists': 'A role with that name already exists.',
  'conflict:section_exists': 'A section with that name already exists.',
  'conflict:already_in_channel': 'Someone you picked is already in this voice channel.',
  'conflict:not_in_voice': 'They are not in a voice channel any more.',
  'conflict:emoji_exists': 'An emoji with that name already exists.',
  'conflict:emoji_limit': 'Server emoji limit reached. Remove one first.',
  'conflict:pending': 'Another change is still running. Try again in a moment.',
  file_too_large: 'That file is too large for this server.',
  request_too_large: 'That is too large for this server.',
  unauthenticated: 'Sign in again to make changes.',
  'invalid_input:name': 'Enter a name (1–32 characters for a role, up to 64 for a channel or section).',
  'invalid_input:color': 'Pick a colour.',
  'invalid_input:permissions': 'One of those permissions can’t be set on this role.',
  'invalid_input:reason': 'Keep the reason under 240 characters.',
  'invalid_input:topic': 'Keep the topic under 120 characters.',
  'invalid_input:role_id': 'The everyone role can’t be given or taken away.',
  'invalid_input:member_ids': 'Pick between 1 and 20 members.',
  'invalid_input:confirm_token': 'The confirmation ran out. Delete again to get a fresh one.',
  'invalid_input:allow': 'That permission can’t be set here.',
  'invalid_input:deny': 'That permission can’t be set here.',
  'invalid_input:overrides': 'That permission can’t be set here.',
  'invalid_input:rgba': 'That image can’t be used as an icon.',
  'invalid_input:icon_rgba': 'That image can’t be used as an icon.',
};
export function errorText(e) {
  const code = e?.message || String(e);
  if (code === 'rate_limited') {
    const s = Math.max(1, Math.ceil((e?.retryAfterMs ?? 30000) / 1000));
    return 'Too many invites just now. Try again in ' + s + (s === 1 ? ' second.' : ' seconds.');
  }
  if (code === 'Failed to fetch' || e?.name === 'TypeError' || e?.name === 'TimeoutError') return 'Can’t reach the server. Check your connection and try again.';
  return ERRORS[code] || (code.startsWith('invalid_input:') ? 'Check the ' + code.slice(14).replace(/_/g, ' ') + '.' : 'Not saved. Try again.');
}

function button(text, className, run, symbol = '') {
  const b = el('button', '', className);
  b.type = 'button';
  if (symbol) b.append(icon(symbol, 0, 's'));
  if (text) b.append(el('span', text));
  if (run) b.onclick = run;
  return b;
}
// A disabled control keeps its reason: the tooltip, and its accessible
// description, so a screen reader hears why too.
function disable(control, reason) {
  control.disabled = !!reason;
  if (reason) {
    control.title = reason;
    control.dataset.reason = reason;
  } else if (control.dataset.reason) {
    control.removeAttribute('title');
    delete control.dataset.reason;
  }
  return control;
}
const listFormat = (names) => new Intl.ListFormat('en', { style: 'long', type: 'conjunction' }).format(names);
const sortByPosition = (a, b) => (a.position ?? 0) - (b.position ?? 0) || a.channel_id - b.channel_id;

// ---------------------------------------------------------------- dialogs
// One modal dialog for every management question. `actions`: { label,
// kind: 'primary' | 'danger' | 'cancel', run }; run may throw (shown inline,
// the dialog stays) or return false (stays, no error). Only a primary
// action can be the implicit submit. Danger requires explicit activation.
function dialogShell() {
  let d = $('mgmt-dialog');
  if (d) return d;
  d = document.createElement('dialog');
  d.id = 'mgmt-dialog';
  d.setAttribute('aria-labelledby', 'mgmt-title');
  d.addEventListener('close', () => {
    // The close event comes a task later: another dialog may have opened in
    // this element since (openDialog has ended the old one already).
    if (d.open) return;
    const back = d.opener;
    d.opener = null;
    d.life?.abort();
    d.replaceChildren();
    if (back?.isConnected && !back.closest('[inert]')) back.focus({ preventScroll: true });
  });
  document.body.append(d);
  return d;
}
export function openDialog({ title, lead = '', body = [], actions = [], opener = document.activeElement, className = '', focus = null }) {
  const d = dialogShell();
  if (d.open) { d.opener = null; d.close(); }
  d.life?.abort();
  const life = d.life = new AbortController();
  const active = () => d.open && d.life === life && !life.signal.aborted;
  d.className = 'mgmt-dialog' + (className ? ' ' + className : '');
  d.opener = opener instanceof HTMLElement ? opener : null;
  const heading = el('h2', title);
  heading.id = 'mgmt-title';
  const error = el('p', '', 'mgmt-error');
  error.id = 'mgmt-error';
  error.setAttribute('role', 'alert');
  error.hidden = true;
  const form = el('form', '', 'mgmt-form');
  form.noValidate = true;
  const nodes = [heading];
  if (lead) { const p = el('p', lead, 'mgmt-lead'); p.id = 'mgmt-lead'; d.setAttribute('aria-describedby', 'mgmt-lead'); nodes.push(p); }
  else d.removeAttribute('aria-describedby');
  form.append(...body, error);
  const bar = el('div', '', 'dialog-actions');
  const buttons = [];
  const destructive = actions.some((a) => a.kind === 'danger');
  let cancel;
  let submit = null;
  const api = {
    dialog: d, form, signal: life.signal,
    error(text) { error.textContent = text || ''; error.hidden = !text; },
    close() { if (active()) d.close(); },
    busy(on) { for (const b of buttons) b.disabled = on || !!b.dataset.reason; form.setAttribute('aria-busy', String(!!on)); },
  };
  for (const a of actions) {
    const b = button(a.label, a.kind === 'danger' ? 'is-danger' : a.kind === 'primary' ? 'btn-accent' : '', null);
    b.dataset.action = a.key || a.kind || 'action';
    if (a.disabled) disable(b, a.disabled);
    buttons.push(b);
    if (a.kind === 'cancel') {
      cancel = b;
      b.autofocus = destructive;
      b.onclick = () => api.close();
      bar.append(b);
      continue;
    }
    const go = async () => {
      if (!active() || b.disabled || form.getAttribute('aria-busy') === 'true') return;
      api.error('');
      api.busy(true);
      try {
        const keep = await a.run(api);
        if (keep !== false) api.close();
      } catch (e) {
        if (active()) api.error(errorText(e));
      } finally {
        if (active()) api.busy(false);
      }
    };
    b.onclick = go;
    if (!submit && a.kind === 'primary') { submit = go; b.type = 'submit'; b.onclick = null; }
    bar.append(b);
  }
  form.onsubmit = (e) => { e.preventDefault(); submit?.(); };
  form.append(bar);
  nodes.push(form);
  d.replaceChildren(...nodes);
  d.showModal();
  const first = (destructive && cancel) || focus?.() || form.querySelector('input:not([type=hidden]):not(:disabled), textarea, select') || buttons.find((b) => !b.disabled && b.type === 'submit') || buttons[0];
  first?.focus();
  return api;
}
function field(labelText, control, hint = '') {
  const label = el('label', '', 'mgmt-field');
  label.append(el('span', labelText, 'mgmt-label'), control);
  if (hint) {
    const small = el('small', hint, 'mgmt-hint');
    small.id = 'mgmt-hint-' + Math.random().toString(36).slice(2, 8);
    control.setAttribute('aria-describedby', small.id);
    label.append(small);
  }
  return label;
}
function input(value = '', { maxLength = 64, placeholder = '', required = false, name = '' } = {}) {
  const i = el('input');
  i.value = value;
  i.maxLength = maxLength;
  i.autocomplete = 'off';
  if (placeholder) i.placeholder = placeholder;
  if (required) i.required = true;
  if (name) i.name = name;
  return i;
}
function switchRow(labelText, hint, checked, onChange, info) {
  const row = el(info ? 'div' : 'label', '', 'mgmt-switch');
  const copy = el(info ? 'label' : 'span', '', 'mgmt-switch-copy');
  const title = el('b', labelText), help = el('small', hint);
  copy.append(title, help);
  const box = el('input');
  box.type = 'checkbox';
  box.className = 'sw';
  box.setAttribute('role', 'switch');
  box.checked = !!checked;
  if (onChange) box.onchange = () => onChange(box.checked, box);
  row.append(copy);
  if (info) {
    const { id, expanded } = info;
    copy.htmlFor = id;
    title.id = id + '-name';
    box.setAttribute('aria-labelledby', title.id);
    help.id = id + '-help';
    const { button, expand } = settingInfo(title, help);
    button.dataset.ctl = 'about:' + id;
    expand(expanded.has(id));
    button.onclick = () => {
      if (help.hidden) expanded.add(id);
      else expanded.delete(id);
      expand(help.hidden);
    };
    row.append(button);
  }
  row.append(box);
  return [row, box];
}

// ---------------------------------------------------------------- the module
// ctx: store(), me(), members(), channels(), sections(),
// badge(kind, row, name), memberName(id), openMenu(anchor, at, label,
// entries), refresh(), status(text), media(), serverName(), openChannel(c),
// joinVoice(channelId), openLinkInvite(channelId, opener), encodePicture(file),
// onPermissions(), openSettings(page), onVoiceInvite(), syncInviteRows().
export function createManagement(ctx) {
  const state = { loaded: false, isOwner: false, highest: 0, server: new Set(), channels: new Map(), sig: '' };
  let rolesCache = null;
  let rolesRead = 0;
  let loading = null;
  const host = (op, fields = {}) => {
    const st = ctx.store();
    if (!st) return Promise.reject(Error('signed out'));
    return st.host('account', { op, ...fields });
  };
  const me = () => ctx.me() || {};
  const memberById = (id) => (ctx.members() || []).find((m) => m.member_id === id) || null;
  const channelById = (id) => (ctx.channels() || []).find((c) => c.channel_id === id) || null;
  const nameOf = (id) => memberById(id)?.display_name || ctx.memberName(id) || 'Member';

  // ------------------------------------------------ effective permissions
  async function loadPermissions() {
    if (loading) return loading;
    const st = ctx.store();
    loading = (async () => {
      try {
        const r = await st.host('account', { op: 'my_permissions' });
        if (st !== ctx.store()) return;
        const sig = JSON.stringify(r);
        state.loaded = true;
        state.isOwner = !!r.is_owner;
        state.highest = Number(r.highest_role_position) || 0;
        state.server = new Set(Array.isArray(r.server) ? r.server : []);
        state.channels = new Map(Object.entries(r.channels || {}).map(([id, list]) => [Number(id), new Set(list)]));
        if (sig !== state.sig) { state.sig = sig; ctx.onPermissions?.(); }
      } finally { loading = null; }
    })();
    return loading;
  }
  function reset() {
    inviteRequest++;
    rolesRead++;
    rolesView.request++;
    rolesView.edits.clear();
    $('role-save-error')?.replaceChildren();
    Object.assign(rolesView, { root: null, selected: null, error: '', list: [], creating: '', recipient: null });
    Object.assign(state, { loaded: false, isOwner: false, highest: 0, server: new Set(), channels: new Map(), sig: '' });
    rolesCache = null;
    for (const entry of [...inviteCards.values()]) entry.remove();
    for (const card of document.querySelectorAll('.voice-invite-card')) card.remove();
    inviteCards.clear();
    syncVoiceInviteMarks();
  }
  const isOwner = () => state.loaded ? state.isOwner : me().rank === 'owner';
  function can(perm) {
    if (isOwner()) return true;
    if (!state.loaded) return (RANK_PERMS[me().rank] || RANK_PERMS.member).includes(perm);
    return state.server.has('administrator') || state.server.has(perm);
  }
  // In a channel: its resolved set (a channel this member cannot view is
  // not listed, so nothing). A direct message is the pair's own.
  function canIn(channelId, perm) {
    const c = channelById(channelId);
    if (!c || c.isDm || c.peer_id != null) return !!c || perm !== 'manage_messages';
    if (isOwner()) return true;
    if (!state.loaded) return can(perm);
    if (state.server.has('administrator')) return true;
    return !!state.channels.get(channelId)?.has(perm);
  }
  // Why this member may not act on `target` (null: may). Hierarchy: the
  // target's highest role must be strictly below the actor's; nobody acts
  // on the owner or on themselves here.
  function hierarchyBlock(target) {
    if (!target) return 'They are no longer a member.';
    if (target.member_id === me().member_id) return 'You can’t do this to yourself.';
    if (target.rank === 'owner') return 'Nobody can act on the server owner.';
    if (isOwner()) return null;
    const mine = state.loaded ? state.highest : (me().highest_role_position ?? 0);
    if ((target.highest_role_position ?? 0) >= mine) return target.display_name + '’s highest role isn’t below yours.';
    return null;
  }
  const myHighest = () => (isOwner() ? Infinity : state.highest);
  function roleBlock(role) {
    if (!can('manage_roles')) return 'You need the Manage roles permission.';
    if (isOwner() || role.is_everyone) return null;
    if (role.position >= myHighest()) return 'You can only edit roles below your highest role.';
    return null;
  }
  // A permission bit this member may grant (anti-escalation).
  function grantBlock(perm, role) {
    if (role?.is_everyone && perm === 'administrator') return 'The everyone role can’t be an administrator.';
    if (isOwner() || can('administrator')) return null;
    if (!can(perm)) return 'You can only grant permissions you have yourself.';
    return null;
  }

  async function roles(fresh = false) {
    if (!fresh && rolesCache) return rolesCache;
    const read = ++rolesRead;
    const store = ctx.store();
    const { roles: list } = await host('list_roles');
    if (store !== ctx.store()) return [];
    // Other role consumers share this cache. An older response must not
    // refill it after a write or replace a more recent list.
    if (read === rolesRead) rolesCache = list || [];
    return list || [];
  }
  const everyoneRole = (list) => list.find((r) => r.is_everyone);
  function roleColor(role) { return role?.color || null; }
  function roleDot(role) {
    const dot = el('span', '', 'role-dot');
    dot.setAttribute('aria-hidden', 'true');
    if (roleColor(role)) dot.style.background = roleColor(role);
    else dot.classList.add('is-plain');
    return dot;
  }
  const after = async (fn) => { try { await fn(); } catch {} };
  // After a change: permissions and the page catch up (the host's events
  // say the same a moment later; this is for the one who asked).
  function changed() {
    rolesRead++;
    rolesCache = null;
    after(loadPermissions);
    ctx.refresh();
  }

  // ------------------------------------------------ Settings › People › Roles & permissions
  const rolesView = { root: null, selected: null, error: '', drag: null, request: 0, list: [], creating: '', recipient: null, edits: new Map() };
  async function renderRoles(root = rolesView.root, { fresh = true } = {}) {
    if (!root) return;
    rolesView.root = root;
    const request = ++rolesView.request;
    let list;
    try { list = await roles(fresh); }
    catch (e) {
      if (request !== rolesView.request) return;
      const retry = button('Try again', 'btn', () => renderRoles(root), 'refresh');
      retry.dataset.ctl = 'roles:retry';
      const box = el('div', '', 'roles-failed');
      box.append(el('p', 'Couldn’t load the roles: ' + errorText(e), 'mgmt-error'), retry);
      root.replaceChildren(box);
      return;
    }
    if (!root.isConnected || request !== rolesView.request) return;
    rolesView.list = list;
    drawRoles(list);
  }
  function drawRoles(list) {
    const root = rolesView.root;
    const ordered = [...list].sort((a, b) => b.position - a.position || a.role_id - b.role_id);
    if (!ordered.some((r) => r.role_id === rolesView.selected)) rolesView.selected = ordered[0]?.role_id ?? null;
    if (rolesView.recipient?.role !== rolesView.selected) rolesView.recipient = null;
    const focusedRole = document.activeElement?.closest?.('.role-row')?.dataset.roleId;
    const dialog = $('mgmt-dialog');
    const returnCtl = dialog?.open && root.contains(dialog.opener) ? dialog.opener?.dataset.ctl : null;
    const active = root.contains(document.activeElement) ? document.activeElement : null;
    const focusedCtl = active?.dataset.ctl;
    const selection = active?.selectionStart != null ? [active.selectionStart, active.selectionEnd, active.selectionDirection] : null;
    // Replacing a focused field during a host refresh isn't a user blur.
    if (active?.id === 'role-name-input') active.onblur = null;
    const side = el('div', '', 'roles-side');
    const rail = el('ul', '', 'role-rail');
    rail.setAttribute('role', 'listbox');
    rail.setAttribute('aria-label', 'Roles, highest first');
    rail.id = 'role-rail';
    rail.title = 'Higher roles outrank those below. Drag to reorder, or use Move up and Move down.';
    const movable = (role) => !role.is_everyone && !roleBlock(role);
    for (const role of ordered) {
      const li = el('li', '', 'role-row');
      li.dataset.roleId = String(role.role_id);
      li.setAttribute('role', 'option');
      li.setAttribute('aria-selected', String(role.role_id === rolesView.selected));
      li.tabIndex = role.role_id === rolesView.selected ? 0 : -1;
      const grip = el('span', '', 'role-grip');
      grip.append(icon('grid', 0, 'xs'));
      grip.setAttribute('aria-hidden', 'true');
      const name = el('span', role.is_everyone ? '@everyone' : role.name, 'role-name');
      const count = el('small', role.is_everyone ? 'all' : String(role.member_ids?.length || 0), 'role-count tabular');
      li.append(grip, roleDot(role), name, count);
      if (role.is_everyone) li.title = 'Every member has this role';
      else if (movable(role)) hintTitle(li, 'Drag to reorder', keyLabel('Alt+ArrowUp') + ' / ' + keyLabel('Alt+ArrowDown'));
      else li.title = roleBlock(role) || '';
      li.setAttribute('aria-label', (role.is_everyone ? '@everyone' : role.name) + ', ' + (role.is_everyone ? 'every member' : (role.member_ids?.length || 0) + ' members') + (role.builtin ? ', built in' : ''));
      li.onclick = () => {
        rolesView.selected = role.role_id;
        drawRoles(list);
        if (document.body.dataset.layout === 'phone') {
          const detail = root.querySelector('.role-detail');
          detail.focus({ preventScroll: true });
          detail.scrollIntoView({ block: 'start' });
        } else root.querySelector('.role-row[aria-selected=true]')?.focus();
      };
      li.onkeydown = (e) => {
        const rows = [...rail.children];
        const at = rows.indexOf(li);
        if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); li.click(); return; }
        if (e.altKey && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
          e.preventDefault();
          if (movable(role)) moveRole(role, e.key === 'ArrowUp' ? -1 : 1, list);
          return;
        }
        if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
          e.preventDefault();
          const next = rows[at + (e.key === 'ArrowDown' ? 1 : -1)];
          if (next) { rolesView.selected = Number(next.dataset.roleId); drawRoles(list); rolesView.root.querySelector('.role-row[aria-selected=true]')?.focus(); }
        }
      };
      if (movable(role)) {
        li.draggable = true;
        li.ondragstart = (e) => { rolesView.drag = role.role_id; li.classList.add('is-dragging'); e.dataTransfer.effectAllowed = 'move'; e.dataTransfer.setData('text/plain', 'role:' + role.role_id); };
        li.ondragend = () => { rolesView.drag = null; li.classList.remove('is-dragging'); rail.querySelectorAll('.drop-before, .drop-after').forEach((n) => n.classList.remove('drop-before', 'drop-after')); };
      }
      if (movable(role)) {
        li.ondragover = (e) => {
          if (rolesView.drag == null || rolesView.drag === role.role_id) return;
          e.preventDefault();
          const r = li.getBoundingClientRect();
          const below = e.clientY > r.top + r.height / 2;
          li.classList.toggle('drop-after', below);
          li.classList.toggle('drop-before', !below);
        };
        li.ondragleave = () => li.classList.remove('drop-before', 'drop-after');
        li.ondrop = (e) => {
          e.preventDefault();
          const below = li.classList.contains('drop-after');
          li.classList.remove('drop-before', 'drop-after');
          const dragged = rolesView.drag;
          if (dragged == null || dragged === role.role_id) return;
          // Only the roles this member may move: the host reorders them
          // among their own slots and leaves the rest where they are.
          const ids = ordered.filter((r) => movable(r) && r.role_id !== dragged).map((r) => r.role_id);
          ids.splice(ids.indexOf(role.role_id) + (below ? 1 : 0), 0, dragged);
          reorderRoles(ids, list);
        };
      }
      rail.append(li);
    }
    const create = el('form', '', 'role-create');
    create.id = 'role-create-form';
    const nameInput = input(rolesView.creating, { maxLength: 32, placeholder: 'New role name' });
    nameInput.dataset.ctl = 'role:create-name';
    nameInput.oninput = () => { rolesView.creating = nameInput.value; };
    nameInput.id = 'role-create-name';
    nameInput.setAttribute('aria-label', 'New role name');
    const add = button('Create role', 'btn btn-accent', null, 'plus');
    add.type = 'submit';
    const createBlock = can('manage_roles') ? null : 'You need the Manage roles permission.';
    disable(add, createBlock); disable(nameInput, createBlock);
    create.append(nameInput, add);
    create.onsubmit = async (e) => {
      e.preventDefault();
      const name = nameInput.value.trim();
      if (!name) { setRolesError('Enter a name for the role.'); nameInput.focus(); return; }
      add.disabled = true;
      try {
        const role = await host('create_role', { name });
        rolesView.selected = role.role_id;
        rolesView.error = '';
        rolesView.creating = nameInput.value = '';
        changed();
        await renderRoles();
        ctx.toast?.('Role created.');
        rolesView.root.querySelector('#role-name-input')?.focus();
      } catch (err) { setRolesError(errorText(err)); add.disabled = false; }
    };
    side.append(rail, create);
    const role = ordered.find((r) => r.role_id === rolesView.selected);
    const detail = role ? roleDetail(role, list, ordered) : el('div', 'No roles.', 'role-detail');
    const error = el('p', rolesView.error, 'mgmt-error roles-error');
    error.setAttribute('role', 'alert');
    error.hidden = !rolesView.error;
    rolesView.root.replaceChildren(error, side, detail);
    if (returnCtl) dialog.opener = root.querySelector('[data-ctl="' + CSS.escape(returnCtl) + '"]');
    if (focusedRole) rolesView.root.querySelector('.role-row[data-role-id="' + focusedRole + '"]')?.focus({ preventScroll: true });
    else if (focusedCtl) {
      const next = root.querySelector('[data-ctl="' + CSS.escape(focusedCtl) + '"]');
      next?.focus({ preventScroll: true });
      if (selection) next?.setSelectionRange(...selection);
    }
  }
  function setRolesError(text) {
    rolesView.error = text;
    const box = rolesView.root?.querySelector('.roles-error');
    if (box) { box.textContent = text; box.hidden = !text; }
  }
  // The host replaces the whole permission set. Serialize edits per role
  // and apply each toggle to the last acknowledged set, never a draft grant.
  function saveRole(id, edit, key, value) {
    if (rolesView.edits.get(id) !== edit) return;
    if (edit.pending.get(key)?.value === value) return;
    // A → B → A is three operations. Acknowledging the first A may
    // update the server baseline but must leave the last A pending.
    const operation = { value };
    const latestEdit = () => edit.pending.get(key) === operation;
    const permission = PERMS.includes(key);
    edit.pending.set(key, operation);
    edit.errors.delete(key);
    $('role-save-error')?.replaceChildren();
    const status = rolesView.selected === id && rolesView.root?.querySelector('.role-state');
    if (status) status.textContent = 'Saving…';
    if (permission && rolesView.selected === id) {
      // The confirmation may outlive its original switch after a refresh.
      const sw = rolesView.root?.querySelector('[data-perm="' + key + '"]');
      if (sw) sw.checked = value;
    }
    const current = () => rolesView.edits.get(id) === edit;
    edit.tail = edit.tail.then(async () => {
      if (!current()) return;
      const role = rolesView.list.find((r) => r.role_id === id);
      if (!role) {
        if (latestEdit()) edit.pending.delete(key);
        return;
      }
      const fields = { role_id: id };
      if (permission) {
        fields.permissions = PERMS.filter((p) => p === key ? value : role.permissions?.includes(p));
      } else fields[key] = value;
      try {
        const saved = await host(permission ? 'set_role_permissions' : 'update_role', fields);
        if (!current()) return;
        // An outstanding render may still hold the list from before this
        // write. Keep its response out of the next serialized permission set.
        rolesView.request++;
        const latest = rolesView.list.find((r) => r.role_id === id);
        if (latest) Object.assign(latest, fields, saved);
        changed();
        if (!latestEdit()) return;
        if (key === 'name' && edit.name?.trim() === value) delete edit.name;
        if (key === 'color') delete edit.color;
        edit.saved = true;
        ctx.toast?.(key === 'name' ? 'Role name saved.' : key === 'color' ? 'Role colour saved.' : PERM_INFO[key][0] + (value ? ' enabled.' : ' disabled.'));
      } catch (e) {
        if (!current() || !latestEdit()) return;
        const label = permission ? PERM_INFO[key][0] : key === 'name' ? 'Role name' : 'Colour';
        edit.errors.set(key, label + ' not saved. ' + errorText(e));
        if (key === 'name') edit.refusedName = value;
        $('role-save-error')?.replaceChildren(edit.errors.get(key));
      }
      if (latestEdit()) edit.pending.delete(key);
      if (rolesView.root?.isConnected) drawRoles(rolesView.list);
    });
  }
  function roleDetail(role, list, ordered) {
    const id = role.role_id;
    if (!rolesView.edits.has(id)) rolesView.edits.set(id, { pending: new Map(), errors: new Map(), tail: Promise.resolve() });
    const edit = rolesView.edits.get(id);
    const box = el('div', '', 'role-detail');
    box.tabIndex = -1;
    box.setAttribute('role', 'group');
    box.setAttribute('aria-label', 'Role ' + (role.is_everyone ? '@everyone' : role.name));
    const block = roleBlock(role);
    const head = el('div', '', 'role-detail-head');
    const name = input(role.is_everyone ? 'everyone' : edit.name ?? role.name, { maxLength: 32 });
    name.id = 'role-name-input';
    name.dataset.ctl = 'role:name';
    name.setAttribute('aria-label', 'Role name');
    disable(name, role.is_everyone ? 'The everyone role can’t be renamed.' : block);
    const color = el('input');
    color.type = 'color';
    const shade = 'color' in edit ? edit.color : role.color;
    color.id = 'role-color';
    color.dataset.ctl = 'role:color';
    color.setAttribute('aria-label', 'Role colour');
    disable(color, block);
    const status = el('p', '', 'mgmt-note role-state');
    status.textContent = edit.pending.size ? 'Saving…' : edit.errors.size ? 'Changes not saved' : edit.name != null ? 'Unsaved name' : edit.saved ? 'Saved' : '';
    name.title = 'Changes save as you edit.';
    const swatches = el('div', '', 'role-swatches');
    swatches.setAttribute('role', 'group');
    swatches.setAttribute('aria-label', 'Colours');
    const paintColor = (value) => {
      color.value = value || '#8d8d8d';
      // An uncoloured role stays uncoloured until a colour is picked.
      color.dataset.cleared = value ? '' : '1';
      for (const swatch of swatches.children)
        swatch.setAttribute('aria-pressed', String(swatch.dataset.ctl === 'role:swatch:' + (value || 'none')));
    };
    const saveColor = (value) => {
      if (value === (shade || null) && !edit.errors.has('color') && !edit.pending.has('color')) return;
      edit.color = value;
      paintColor(value);
      saveRole(id, edit, 'color', value);
    };
    for (const c of [null, ...PICK_COLORS]) {
      const s = button('', 'role-swatch' + (c ? '' : ' is-none'), () => saveColor(c));
      s.dataset.ctl = 'role:swatch:' + (c || 'none');
      s.setAttribute('aria-label', c ? 'Colour ' + c : 'No colour');
      s.title = c ? c : 'No colour';
      if (c) s.style.setProperty('--swatch', c);
      disable(s, block);
      swatches.append(s);
    }
    paintColor(shade);
    color.onchange = () => saveColor(color.value);
    name.oninput = () => {
      edit.name = name.value;
      status.textContent = 'Unsaved name';
    };
    const saveName = () => {
      if (name.disabled || edit.name == null) return;
      const value = name.value.trim();
      if (value === role.name && !edit.pending.has('name')) {
        delete edit.name;
        edit.errors.delete('name');
        name.value = role.name;
        status.textContent = 'Saved';
        head.querySelector('[data-error="name"]')?.remove();
      } else saveRole(id, edit, 'name', value);
    };
    name.onblur = () => {
      if (!edit.errors.has('name') || edit.refusedName !== name.value.trim()) saveName();
    };
    name.onkeydown = (e) => { if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); saveName(); } };
    const titleRow = el('div', '', 'role-title-row');
    titleRow.append(roleDot(role), name, color);
    head.append(titleRow, status, swatches);
    const showError = (parent, key) => {
      if (!edit.errors.has(key)) return;
      const message = el('p', edit.errors.get(key), 'mgmt-error');
      message.dataset.error = key;
      if (key === 'color') message.append(button('Retry', 'btn', () => saveColor(edit.color)));
      parent.append(message);
    };
    showError(head, 'name');
    showError(head, 'color');
    // Hierarchy: up, down, delete.
    const tools = el('div', '', 'role-tools');
    const above = ordered.filter((r) => !r.is_everyone);
    const at = above.findIndex((r) => r.role_id === role.role_id);
    const mine = ordered.filter((r) => !r.is_everyone && !roleBlock(r));
    const mi = mine.findIndex((r) => r.role_id === role.role_id);
    const up = button('Move up', 'btn ghost', () => moveRole(role, -1, list), 'up');
    up.dataset.ctl = 'role:up';
    const down = button('Move down', 'btn ghost', () => moveRole(role, 1, list), 'down');
    down.dataset.ctl = 'role:down';
    const upBlock = role.is_everyone ? 'The everyone role is always last.' : block || (at <= 0 ? 'Already the highest role.' : mi <= 0 ? 'You can’t move a role above your own highest role.' : null);
    const downBlock = role.is_everyone ? 'The everyone role is always last.' : block || (at === above.length - 1 || mi === mine.length - 1 ? 'Already the lowest role.' : null);
    disable(up, upBlock); disable(down, downBlock);
    const del = button('Delete role', 'btn ghost is-danger', () => confirmDeleteRole(role, del), 'trash');
    del.dataset.ctl = 'role:delete';
    disable(del, role.is_everyone ? 'The everyone role can’t be deleted.' : block);
    tools.append(up, down, del);
    head.append(tools);
    if (role.builtin === 'moderator') head.append(el('p', 'Built-in role. Members given Moderator in older clients get this role.', 'mgmt-note'));
    if (role.is_everyone) head.append(el('p', 'Every member has this role. Its permissions are the defaults everyone starts from.', 'mgmt-note'));
    if (block && !role.is_everyone) head.append(el('p', block, 'mgmt-note is-warn'));
    box.append(head);
    // Keep an explicit collapse and open help across roster refreshes.
    edit.help ??= new Set();
    const perms = new Set(role.permissions || []);
    const permissions = el('details', '', 'settings-fold');
    permissions.id = 'role-advanced';
    const summary = el('summary', 'Permissions', 'card-h');
    summary.dataset.ctl = 'role:permissions';
    summary.append(el('small', String(Object.keys(PERM_INFO).length)), icon('down', 16));
    permissions.append(summary);
    permissions.open = edit.expanded !== false || edit.errors.size > 0;
    permissions.ontoggle = () => { if (permissions.isConnected) edit.expanded = permissions.open; };
    box.append(permissions);
    for (const [group, keys] of PERM_GROUPS) {
      const set = el('fieldset', '', 'perm-group');
      set.append(el('legend', group));
      for (const key of keys) {
        let [label, hint] = PERM_INFO[key];
        if (key === 'manage_invites') hint = 'See and revoke everyone’s invite links.';
        if (key === 'manage_expressions') hint = 'Delete anyone’s custom emoji and soundboard clips.';
        const reason = block || grantBlock(key, role);
        const idForKey = 'role-permission-' + key;
        const risky = key === 'administrator' || (role.is_everyone && /^(manage_|kick_|ban_|move_|mute_)/.test(key));
        const [row, box2] = switchRow(label, hint, edit.pending.get(key)?.value ?? perms.has(key), (on, sw) => {
          const save = () => saveRole(id, edit, key, on);
          if (on && risky) {
            sw.checked = false;
            openDialog({
              title: 'Grant ' + label + ' to ' + (role.is_everyone ? '@everyone' : role.name) + '?',
              lead: (role.is_everyone ? 'This affects every member. ' : 'This affects everyone with this role. ') + hint,
              opener: sw, actions: [{ label: 'Cancel', kind: 'cancel' }, { label: 'Grant permission', kind: 'danger', key: 'grant', run: save }],
            });
          } else save();
        }, risky ? null : { id: idForKey, expanded: edit.help });
        box2.id = idForKey;
        box2.dataset.perm = key;
        box2.dataset.ctl = 'perm:' + key;
        disable(box2, reason);
        if (reason) row.title = reason;
        if (key === 'administrator') row.classList.add('is-admin');
        set.append(row);
        showError(set, key);
      }
      permissions.append(set);
    }
    // Members.
    const who = el('section', '', 'role-members');
    who.id = 'role-members';
    who.append(el('h4', 'Members'));
    if (role.is_everyone) who.append(el('p', 'Everyone on the server has this role.', 'mgmt-note'));
    else {
      const chips = el('div', '', 'role-holders');
      const held = (role.member_ids || []).map(memberById).filter(Boolean);
      for (const m of held) {
        const chip = el('span', '', 'role-chip');
        chip.append(ctx.badge('member', m), document.createTextNode(m.display_name));
        const x = button('', 'role-chip-x', async () => {
          x.disabled = true;
          try { await host('unassign_role', { role_id: role.role_id, member_id: m.member_id }); rolesView.error = ''; changed(); await renderRoles(); ctx.toast?.(m.display_name + ' no longer has ' + role.name + '.'); }
          catch (e) { setRolesError(errorText(e)); x.disabled = false; }
        }, 'x');
        x.setAttribute('aria-label', 'Remove ' + role.name + ' from ' + m.display_name);
        x.dataset.ctl = 'role:remove:' + m.member_id;
        disable(x, block || hierarchyBlockForRoles(m));
        if (!x.title) x.title = 'Remove from ' + m.display_name;
        chip.append(x);
        chips.append(chip);
      }
      if (!held.length) chips.append(el('span', 'No one yet', 'role-chip is-none'));
      who.append(chips);
      const addRow = el('div', '', 'role-add');
      const pick = el('select');
      pick.setAttribute('aria-label', 'Member to give ' + role.name);
      pick.dataset.ctl = 'role:add-member';
      const candidates = (ctx.members() || []).filter((m) => !(role.member_ids || []).includes(m.member_id));
      pick.append(new Option('Add a member…', ''), ...candidates.map((m) => {
        const o = new Option(m.display_name, m.member_id);
        const r = hierarchyBlockForRoles(m);
        if (r) { o.disabled = true; o.title = r; o.textContent += ' (' + (m.rank === 'owner' ? 'owner' : 'not below you') + ')'; }
        return o;
      }));
      // A roster refresh can replace the select between the pick and Add.
      // Never carry that choice to a different role or a newly ineligible person.
      const previous = rolesView.recipient?.member;
      if (previous && !block && [...pick.options].some(o => o.value === previous && !o.disabled)) {
        pick.value = previous;
      } else rolesView.recipient = null;
      pick.onchange = () => {
        rolesView.recipient = pick.value ? { role: role.role_id, member: pick.value } : null;
      };
      const give = button('Add', 'btn', async () => {
        const id = Number(pick.value);
        if (!id) { setRolesError('Choose a member to add.'); pick.focus(); return; }
        give.disabled = true;
        try { await host('assign_role', { role_id: role.role_id, member_id: id }); rolesView.error = ''; changed(); await renderRoles(); ctx.toast?.(nameOf(id) + ' now has ' + role.name + '.'); }
        catch (e) { setRolesError(errorText(e)); give.disabled = false; }
      });
      give.dataset.ctl = 'role:add';
      disable(pick, block); disable(give, block);
      addRow.append(pick, give);
      who.append(addRow);
    }
    box.append(who);
    return box;
  }
  // Giving or taking a role: the member must be below the actor (the owner
  // may change anyone's, their own included).
  function hierarchyBlockForRoles(m) {
    if (isOwner()) return m.rank === 'owner' && m.member_id !== me().member_id ? 'Nobody can act on the server owner.' : null;
    return hierarchyBlock(m);
  }
  // One step among the roles this member may move (a non-owner's are those
  // below their highest role; the host checks every one it is sent).
  async function moveRole(role, step, list) {
    const ids = [...list].filter((r) => !r.is_everyone && !roleBlock(r)).sort((a, b) => b.position - a.position || a.role_id - b.role_id).map((r) => r.role_id);
    const at = ids.indexOf(role.role_id);
    const to = at + step;
    if (at < 0 || to < 0 || to >= ids.length) return;
    ids.splice(at, 1);
    ids.splice(to, 0, role.role_id);
    await reorderRoles(ids, list);
  }
  async function reorderRoles(ids, list) {
    // Shown at once in the new order; the host's answer settles it.
    // As the host does: these roles take their own slots, highest first.
    const byId = new Map(list.map((r) => [r.role_id, r]));
    const preview = list.map((r) => ({ ...r }));
    const slots = ids.map((id) => byId.get(id)?.position ?? 0).sort((a, b) => b - a);
    ids.forEach((id, i) => { const r = preview.find((x) => x.role_id === id); if (r) r.position = slots[i]; });
    drawRoles(preview);
    try {
      await host('reorder_roles', { role_ids: ids });
      rolesView.error = '';
      changed();
      await renderRoles();
      const moved = ids.map((id) => byId.get(id)?.name).filter(Boolean);
      ctx.toast?.('Role order saved: ' + moved.slice(0, 3).join(', ') + (moved.length > 3 ? '…' : '') + '.');
    } catch (e) { setRolesError(errorText(e)); drawRoles(list); }
  }
  function confirmDeleteRole(role, opener) {
    const n = role.member_ids?.length || 0;
    openDialog({
      title: 'Delete ' + role.name + '?', opener,
      lead: (n ? n + (n === 1 ? ' member loses it' : ' members lose it') + ', along with any channel access it gave. ' : 'Any channel access it gave goes too. ') + 'This can’t be undone.',
      actions: [{ label: 'Cancel', kind: 'cancel' }, { label: 'Delete role', kind: 'danger', key: 'delete-role', run: async () => {
        await host('delete_role', { role_id: role.role_id });
        rolesView.edits.delete(role.role_id);
        rolesView.selected = null;
        changed();
        await renderRoles();
        ctx.toast?.(role.name + ' deleted.');
      } }],
    });
  }

  // ------------------------------------------------ a member's roles (from the member)
  async function openMemberRoles(memberId, opener) {
    const target = memberById(memberId);
    if (!target) return;
    let list;
    try { list = await roles(true); } catch (e) { ctx.status(errorText(e)); return; }
    const assignable = [...list].filter((r) => !r.is_everyone).sort((a, b) => b.position - a.position);
    const rows = el('div', '', 'mgmt-checklist');
    rows.setAttribute('role', 'group');
    rows.setAttribute('aria-label', 'Roles for ' + target.display_name);
    const memberBlock = hierarchyBlockForRoles(target);
    let dlg = null;
    for (const role of assignable) {
      const row = el('label', '', 'mgmt-switch');
      const box = el('input', '', 'sw');
      box.type = 'checkbox';
      box.setAttribute('role', 'switch');
      box.checked = (role.member_ids || []).includes(memberId);
      box.dataset.roleId = String(role.role_id);
      const reason = memberBlock || roleBlock(role);
      disable(box, reason);
      if (reason) row.title = reason;
      const name = el('span', role.name, 'role-name');
      name.prepend(roleDot(role));
      row.append(name, box);
      box.onchange = async () => {
        box.disabled = true;
        try {
          await host(box.checked ? 'assign_role' : 'unassign_role', { role_id: role.role_id, member_id: memberId });
          dlg?.error('');
          changed();
          ctx.toast?.(box.checked ? target.display_name + ' now has ' + role.name + '.' : target.display_name + ' no longer has ' + role.name + '.');
        } catch (e) { box.checked = !box.checked; dlg?.error(errorText(e)); }
        finally { box.disabled = !!box.dataset.reason; }
      };
      rows.append(row);
    }
    if (!assignable.length) rows.append(el('p', 'There are no roles yet. Create one in Settings › People › Roles & permissions.', 'mgmt-note'));
    dlg = openDialog({ title: 'Roles · ' + target.display_name, lead: memberBlock, body: [rows], opener,
      actions: [{ label: 'Done', kind: 'cancel' }] });
  }

  // ------------------------------------------------ Settings › People › Bans
  async function renderBans(root) {
    if (!root) return;
    const list = el('ul', '', 'ban-list');
    list.id = 'bans-list';
    list.tabIndex = -1;
    // A search jump (or Tab) may be on the list when the reply replaces it:
    // focus stays on the same Unban button, else on the new list.
    const draw = (first, ...rest) => {
      const held = root.contains(document.activeElement) ? document.activeElement : null;
      root.replaceChildren(first, ...rest);
      if (held) ([...first.querySelectorAll('[data-ctl]')].find((x) => x.dataset.ctl === held.dataset.ctl) || first).focus({ preventScroll: true });
    };
    let bans;
    try { bans = (await host('list_bans')).bans || []; }
    catch (e) { const failed = el('p', 'Couldn’t load bans: ' + errorText(e), 'mgmt-error'); failed.tabIndex = -1; draw(failed); return; }
    $('bans-count') && ($('bans-count').textContent = String(bans.length));
    const status = el('p', '', 'sst');
    status.setAttribute('role', 'status');
    for (const b of bans) {
      const li = el('li', '', 'ban-row');
      li.append(ctx.badge('member', { member_id: b.member_id, display_name: b.display_name }));
      const who = el('div', '', 'ban-who');
      who.append(el('b', b.display_name), el('small', (b.username ? '@' + b.username + ' · ' : '') + 'Banned by ' + (b.banned_by_name || 'a moderator') + ' · ' + dateTime(b.banned_at * (b.banned_at < 1e12 ? 1000 : 1))));
      if (b.reason) who.append(el('q', b.reason, 'ban-reason'));
      const unban = button('Unban', 'btn', async () => {
        unban.disabled = true;
        try {
          await host('unban_member', { member_id: b.member_id });
          status.className = 'sst ok';
          status.textContent = b.display_name + ' was unbanned. They can rejoin with a new invite.';
          await renderBans(root);
          root.querySelector('.sst')?.replaceWith(status);
        } catch (e) { status.className = 'sst err'; status.textContent = errorText(e); unban.disabled = false; }
      });
      unban.dataset.ctl = 'ban:unban:' + b.member_id;
      unban.setAttribute('aria-label', 'Unban ' + b.display_name);
      li.append(who, unban);
      list.append(li);
    }
    if (!bans.length) list.append(el('li', 'No one is banned.', 'ban-empty'));
    draw(list, status);
  }

  // ------------------------------------------------ moderation
  const inVoice = (id) => {
    const info = ctx.media()?.memberVoiceInfo?.(id);
    return info?.isStreamOnly ? null : info;
  };
  const voiceRooms = () => (ctx.channels() || []).filter((c) => c.kind === 'voice' && c.accessible !== false).sort(sortByPosition);
  // The menu entries a member's menus offer (the member list, the card's
  // Moderate button, a voice tile, a voice row): only what this member's
  // permissions allow; the hierarchy disables, with its reason.
  function memberEntries(memberId, anchor) {
    const target = memberById(memberId);
    if (!target) return [];
    const self = memberId === me().member_id;
    const voice = inVoice(memberId);
    const entries = [];
    const call = ctx.media()?.call;
    if (!self && call?.connected && voice?.channelId !== call.channel) {
      const room = channelById(call.channel);
      if (room && room.accessible !== false) {
        const channelId = room.channel_id;
        entries.push({ symbol: 'adduser', label: 'Invite to ' + room.name, key: 'invite-voice', channelId, run: () => {
          const current = ctx.media()?.call;
          if (!current?.connected || current.channel !== channelId || !memberById(memberId) ||
              channelById(channelId)?.name !== room.name ||
              inVoice(memberId)?.channelId === channelId || !canInviteVoice(channelId)) {
            ctx.status('Voice call changed. No invite sent.');
            return;
          }
          // The host checks the recipient's current channel permissions.
          return sendInvite(channelId, [memberId], null, true);
        } });
      }
    }
    if (self) return entries;
    // Above this member in the hierarchy (the owner, a higher role): none of
    // the moderation actions can work on them, so one line says why instead
    // of a row of disabled items (owner feedback rc.8). Roles… stays: its
    // dialog explains per role.
    const block = hierarchyBlock(target);
    const mutes = can('mute_members') && (voice || target.server_muted);
    const moves = can('move_members') && !!voice;
    const mod = [];
    if (mutes && !block) {
      mod.push({ symbol: target.server_muted ? 'mic' : 'micoff', label: target.server_muted ? 'Server unmute' : 'Server mute', key: 'server-mute',
        run: () => serverMute(target, !target.server_muted) });
    }
    if (moves && !block) {
      const rooms = voiceRooms().filter((c) => c.channel_id !== voice.channelId);
      mod.push({ symbol: 'right', label: 'Move to…', key: 'move', popup: 'menu', disabled: rooms.length ? null : 'There is no other voice channel.',
        run: (from) => ctx.openMenu(from?.isConnected ? from : anchor, null, 'Move ' + target.display_name + ' to', rooms.map((c) => ({
          symbol: 'vol', label: c.name, key: 'move:' + c.channel_id, run: () => moveMember(target, c),
        }))) });
      mod.push({ symbol: 'phoneoff', label: 'Disconnect from voice', key: 'disconnect', run: () => disconnect(target) });
    }
    if (can('manage_roles')) mod.push({ symbol: 'shield', label: 'Roles…', key: 'roles', popup: 'dialog', run: (from) => openMemberRoles(memberId, from) });
    if (!block) {
      if (can('kick_members')) mod.push({ symbol: 'x', label: 'Kick…', key: 'kick', popup: 'dialog', danger: true, run: (from) => openKick(target, from) });
      if (can('ban_members')) mod.push({ symbol: 'alert', label: 'Ban…', key: 'ban', popup: 'dialog', danger: true, run: (from) => openBan(target, from) });
    } else if (mutes || moves || can('kick_members') || can('ban_members')) {
      const note = el('p', block, 'menu-foot');
      note.dataset.key = 'mod-block';
      mod.push(note);
    }
    if (mod.length) {
      const firstDanger = mod.findIndex(entry => entry.danger);
      if (firstDanger > 0) mod.splice(firstDanger, 0, 'sep');
      entries.push(...(entries.length ? ['sep'] : []), ...mod);
    }
    return entries;
  }
  // Drag a member between voice rooms in the channel list (owner feedback
  // rc.8), for those with Move members: the "Move to…" action by pointer or
  // touch. A press held still on a room's member (half a second on touch, so
  // the list still scrolls) lifts them; the rooms they can go to light up;
  // letting go over one moves them (the host checks again). A member this
  // one may not move (the hierarchy) lifts too, the rooms marked refused, and
  // letting go says why. Keyboard: the member's menu, Move to….
  // `row`: the member's row; `memberId`, `roomId`: who and from where.
  function decorateOccupant(row, memberId, roomId) {
    if (!can('move_members') || memberId === me().member_id || row.hasAttribute('data-share-only')) return;
    row.dataset.movable = '';
    row.addEventListener('pointerdown', (e) => startDrag(e, row, memberId, roomId));
    // Held on touch: the page does not scroll while the member is carried
    // (a touchmove listener added once the finger is down is not asked).
    row.addEventListener('touchmove', (t) => { if (dragging?.row === row && dragging.armed && t.cancelable) t.preventDefault(); }, { passive: false });
    // The avatar is not dragged out as a picture.
    row.addEventListener('dragstart', (e) => e.preventDefault());
  }
  let dragging = null;
  const DRAG_SLOP = 6, TOUCH_HOLD = 450;
  function startDrag(e, row, memberId, roomId) {
    if (dragging || e.button !== 0 || e.target.closest('.occupant-live-tag')) return;
    const touch = e.pointerType === 'touch';
    const d = { id: e.pointerId, memberId, roomId, row, x: e.clientX, y: e.clientY, touch, armed: !touch, lifted: false, ghost: null, over: null, abort: new AbortController() };
    dragging = d;
    const opts = { signal: d.abort.signal, capture: true };
    // The row as drawn now (a presence change may have redrawn the list).
    if (touch) d.hold = setTimeout(() => { d.armed = true; rowOf(d)?.classList.add('is-held'); }, TOUCH_HOLD);
    window.addEventListener('pointermove', (m) => moveDrag(d, m), opts);
    window.addEventListener('pointerup', (m) => endDrag(d, m), opts);
    window.addEventListener('pointercancel', () => cancelDrag(d), opts);
    // The window losing focus mid-drag (Alt Tab) ends it like a cancel: no
    // release will come.
    window.addEventListener('blur', () => cancelDrag(d), { signal: d.abort.signal });
    window.addEventListener('keydown', (k) => {
      if (k.key !== 'Escape') return;
      if (d.lifted) { k.preventDefault(); k.stopPropagation(); }
      cancelDrag(d);
    }, opts);
    window.addEventListener('contextmenu', (c) => { if (d.lifted) { c.preventDefault(); c.stopImmediatePropagation(); } }, opts);
  }
  function moveDrag(d, e) {
    if (e.pointerId !== d.id) return;
    const far = Math.hypot(e.clientX - d.x, e.clientY - d.y) > DRAG_SLOP;
    if (!d.lifted) {
      if (!far) return;
      // Moved before the hold on touch: a scroll, not a drag.
      if (!d.armed) { cancelDrag(d); return; }
      liftDrag(d);
    }
    e.preventDefault();
    // Move members, and the member's rank, as they are now (a role change
    // while carrying them): without the permission the drag ends.
    if (!can('move_members')) { cancelDrag(d); return; }
    const block = hierarchyBlock(memberById(d.memberId));
    if (block !== d.block) { d.block = block; d.ghost.classList.toggle('is-refused', !!block); }
    d.ghost.style.transform = 'translate(' + Math.round(e.clientX + 12) + 'px, ' + Math.round(e.clientY + 8) + 'px)';
    paintRooms(d, roomAt(e.clientX, e.clientY, d));
  }
  function liftDrag(d) {
    d.lifted = true;
    const target = memberById(d.memberId);
    d.block = hierarchyBlock(target);
    const ghost = el('div', '', 'occupant-ghost' + (d.block ? ' is-refused' : ''));
    ghost.setAttribute('aria-hidden', 'true');
    const badge = d.row.querySelector('.occupant-open')?.firstElementChild?.cloneNode(true);
    if (badge) ghost.append(badge);
    ghost.append(el('span', target?.display_name || 'Member'));
    document.body.append(ghost);
    d.ghost = ghost;
    document.body.classList.add('is-moving-member');
    d.row.classList.add('is-dragging');
    navigator.vibrate?.(10);
  }
  // The voice room under the pointer, other than the one they are in.
  function roomAt(x, y, d) {
    const hit = document.elementFromPoint(x, y)?.closest('#channels .live-room');
    if (!hit) return null;
    const id = roomId(hit);
    return Number.isSafeInteger(id) && id !== d.roomId ? { id } : null;
  }
  // The rooms they can go to light up as targets (refused, for a member
  // this one may not move), the one under the pointer most; painted on every
  // move, so a list redrawn meanwhile (a presence change) is painted too.
  const roomId = (node) => Number(node.id.replace('voice-room-', ''));
  function paintRooms(d, over) {
    for (const room of document.querySelectorAll('#channels .live-room')) {
      const id = roomId(room), other = id !== d.roomId;
      room.classList.toggle('drop-target', other && !d.block);
      room.classList.toggle('drop-refused', other && !!d.block);
      room.classList.toggle('drop-over', other && over?.id === id);
    }
    rowOf(d)?.classList.add('is-dragging');
  }
  const rowOf = (d) => document.querySelector('#channels [data-member-id="' + d.memberId + '"].room-member');
  function endDrag(d, e) {
    if (e.pointerId !== d.id) return;
    // Checked again at the drop, as when carrying them.
    const lifted = d.lifted, over = lifted && can('move_members') ? roomAt(e.clientX, e.clientY, d) : null;
    const block = over && hierarchyBlock(memberById(d.memberId));
    cancelDrag(d);
    if (!lifted) return;
    // The release is not a click on whatever it ends over.
    const swallow = (c) => { c.preventDefault(); c.stopPropagation(); };
    window.addEventListener('click', swallow, { capture: true, once: true });
    setTimeout(() => window.removeEventListener('click', swallow, true));
    if (!over) return;
    const target = memberById(d.memberId), room = channelById(over.id);
    if (block) { ctx.status(block); return; }
    if (!target || !room) return;
    moveMember(target, room);
  }
  function cancelDrag(d) {
    if (dragging !== d) return;
    dragging = null;
    clearTimeout(d.hold);
    d.abort.abort();
    d.ghost?.remove();
    document.body.classList.remove('is-moving-member');
    for (const n of document.querySelectorAll('#channels :is(.drop-target, .drop-refused, .drop-over, .is-dragging, .is-held)')) n.classList.remove('drop-target', 'drop-refused', 'drop-over', 'is-dragging', 'is-held');
  }
  // Settings › People: a member's roles and removal, as buttons (a menu
  // would sit under the modal Settings).
  function memberTools(m) {
    if (!m) return null;
    const tools = el('div', '', 'member-tools');
    const self = m.member_id === me().member_id;
    const block = self ? 'This is you.' : hierarchyBlock(m);
    if (can('manage_roles')) {
      const b = button('Roles…', 'btn ghost', (e) => openMemberRoles(m.member_id, e.currentTarget));
      b.dataset.ctl = 'members:' + m.member_id + ':roles';
      b.setAttribute('aria-label', 'Roles for ' + m.display_name);
      b.setAttribute('aria-haspopup', 'dialog');
      disable(b, hierarchyBlockForRoles(m));
      tools.append(b);
    }
    if (isOwner() && !self) {
      const b = button('Reset password…', 'btn ghost', (e) => openResetPassword(m, e.currentTarget));
      b.dataset.ctl = 'members:' + m.member_id + ':reset-password';
      b.setAttribute('aria-label', 'Reset password for ' + m.display_name);
      b.setAttribute('aria-haspopup', 'dialog');
      tools.append(b);
    }
    if (can('kick_members')) {
      const b = button('Kick…', 'btn ghost', (e) => openKick(m, e.currentTarget));
      b.dataset.ctl = 'members:' + m.member_id + ':kick';
      b.setAttribute('aria-label', 'Kick ' + m.display_name);
      b.setAttribute('aria-haspopup', 'dialog');
      disable(b, block);
      tools.append(b);
    }
    if (can('ban_members')) {
      const b = button('Ban…', 'btn ghost is-danger', (e) => openBan(m, e.currentTarget));
      b.dataset.ctl = 'members:' + m.member_id + ':ban';
      b.setAttribute('aria-label', 'Ban ' + m.display_name);
      b.setAttribute('aria-haspopup', 'dialog');
      disable(b, block);
      tools.append(b);
    }
    return tools.childElementCount ? tools : null;
  }
  async function act(run, done) {
    try { await run(); ctx.status(done); ctx.refresh(); }
    catch (e) { ctx.status(errorText(e)); }
  }
  const serverMute = (target, muted) => act(() => host('set_server_mute', { member_id: target.member_id, muted }),
    muted ? target.display_name + ' is muted by a moderator.' : target.display_name + ' can talk again.');
  const disconnect = (target) => act(() => host('disconnect_voice', { member_id: target.member_id }), target.display_name + ' was disconnected from voice.');
  const moveMember = (target, room) => act(() => host('move_voice_member', { member_id: target.member_id, channel_id: room.channel_id }), target.display_name + ' was moved to ' + room.name + '.');
  function reasonField(placeholder) {
    const area = el('textarea');
    area.maxLength = 240;
    area.rows = 3;
    area.placeholder = placeholder;
    area.name = 'reason';
    return area;
  }
  function openKick(target, opener) {
    const reason = reasonField('Optional. They see it.');
    openDialog({
      title: 'Kick ' + target.display_name + '?', opener, className: 'mod-dialog',
      lead: 'They leave ' + ctx.serverName() + ' at once and can rejoin with a new invite.',
      body: [field('Reason', reason, 'Shown to them on the screen that says they were kicked.')],
      actions: [{ label: 'Cancel', kind: 'cancel' }, { label: 'Kick', kind: 'danger', key: 'kick', run: async () => {
        await host('kick_member', { member_id: target.member_id, ...(reason.value.trim() ? { reason: reason.value.trim() } : {}) });
        ctx.status(target.display_name + ' was kicked.');
        ctx.refresh();
      } }],
    });
  }
  function openResetPassword(target, opener) {
    openDialog({
      title: 'Reset password for ' + target.display_name, opener, className: 'mod-dialog',
      lead: 'Creates a one-time reset code valid for 24 hours. Send it to ' + target.display_name + ' privately — they can enter it under Forgot password on the sign-in screen.',
      body: [],
      actions: [{ label: 'Cancel', kind: 'cancel' }, { label: 'Create reset code', kind: 'primary', key: 'issue-reset', run: async () => {
        const res = await host('issue_reset', { member_id: target.member_id });
        const codeInput = input(res.reset_code || '', {});
        codeInput.readOnly = true;
        codeInput.dataset.ctl = 'reset-code:value';
        const copyBtn = button('Copy', 'btn', async () => {
          try {
            await navigator.clipboard.writeText(codeInput.value);
            copyBtn.querySelector('span').textContent = 'Copied';
            ctx.status('Reset code copied.');
          } catch {
            codeInput.select();
            ctx.status('Copy the selected reset code.');
          }
        }, 'copy');
        copyBtn.dataset.ctl = 'reset-code:copy';
        const row = el('div', '', 'copy-code-row');
        row.append(codeInput, copyBtn);
        const expiry = res.expires_at ? dateTime(res.expires_at * 1000) : '24 hours from now';
        const hint = 'Expires in 24 hours (' + expiry + ').' + (res.has_account === false ? ' They will also choose a username when redeeming it.' : '');
        openDialog({
          title: 'Reset code for ' + target.display_name, opener, className: 'mod-dialog',
          lead: 'Share this one-time code privately. It replaces any earlier reset code and will only be shown once.',
          body: [field('One-time reset code', row, hint)],
          actions: [{ label: 'Done', kind: 'cancel' }],
          focus: () => copyBtn,
        });
        return false;
      } }],
    });
  }
  function openBan(target, opener) {
    const reason = reasonField('Optional. They see it, and it stays in the ban list.');
    openDialog({
      title: 'Ban ' + target.display_name + '?', opener, className: 'mod-dialog',
      lead: 'They leave ' + ctx.serverName() + ' at once and can’t rejoin until someone unbans them in Settings › People › Bans.',
      body: [field('Reason', reason, 'Shown to them, and kept with the ban.')],
      actions: [{ label: 'Cancel', kind: 'cancel' }, { label: 'Ban', kind: 'danger', key: 'ban', run: async () => {
        await host('ban_member', { member_id: target.member_id, ...(reason.value.trim() ? { reason: reason.value.trim() } : {}) });
        ctx.status(target.display_name + ' was banned.');
        ctx.refresh();
      } }],
    });
  }

  // ------------------------------------------------ voice invites
  // Who may invite into `channelId`: someone in it, or with Move members;
  // the host also checks every invitee's access.
  function canInviteVoice(channelId) {
    if (!channelById(channelId)) return false;
    const call = ctx.media()?.call;
    return (call?.connected && call.channel === channelId) || can('move_members');
  }
  function inviteVoiceBlock(channelId) {
    if (canInviteVoice(channelId)) return null;
    return 'Join ' + (channelById(channelId)?.name || 'the channel') + ' to invite members to it.';
  }
  async function sendInvite(channelId, ids, dlg = null, direct = false) {
    const room = channelById(channelId);
    try {
      const res = await host('invite_to_voice', { channel_id: channelId, member_ids: ids });
      const names = ids.map(nameOf);
      const offlineCount = (res?.invites || []).filter((i) => i.offline).length;
      if (res?.invites?.some(i => !i.offline)) ctx.onVoiceInviteSent?.();
      const suffix = offlineCount > 0 ? ' (offline members will see it when they come online)' : '';
      (direct && !offlineCount ? ctx.announce : ctx.status)('Invited ' + listFormat(names.length > 3 ? [...names.slice(0, 3), (names.length - 3) + ' more'] : names) + ' to ' + (room?.name || 'voice') + suffix + '.');
      return true;
    } catch (e) {
      if (dlg) throw e;
      ctx.status(errorText(e));
      return false;
    }
  }
  async function openVoiceInvite(channelId, opener) {
    const room = channelById(channelId);
    if (!room) return;
    const search = input('', { maxLength: 64, placeholder: 'Search members' });
    search.type = 'search';
    search.setAttribute('aria-label', 'Search members');
    search.dataset.ctl = 'vinvite:search';
    const list = el('div', '', 'vinvite-list');
    list.setAttribute('role', 'group');
    list.setAttribute('aria-label', 'Members who can join ' + room.name);
    list.append(el('p', 'Loading members…', 'mgmt-note'));
    const picked = new Set();
    let candidates = [];
    let dlg = null;
    const sendLabel = () => picked.size ? 'Invite ' + picked.size : 'Invite';
    const draw = () => {
      const q = search.value.trim().toLowerCase();
      const shown = candidates.filter((c) => !q || c.display_name.toLowerCase().includes(q));
      list.replaceChildren(...shown.map((c) => {
        const row = el('label', '', 'vinvite-row' + (c.online ? '' : ' is-offline'));
        const box = el('input');
        box.type = 'checkbox';
        box.value = String(c.member_id);
        box.checked = picked.has(c.member_id);
        box.onchange = () => { if (box.checked) picked.add(c.member_id); else picked.delete(c.member_id); sync(); };
        const where = c.in_voice_channel_id != null ? 'In ' + (channelById(c.in_voice_channel_id)?.name || 'voice') : c.online ? 'Online' : 'Offline';
        const copy = el('span', '', 'vinvite-copy');
        copy.append(el('b', c.display_name), el('small', where));
        const dot = el('span', '', 'vinvite-dot' + (c.online ? ' is-on' : ''));
        dot.setAttribute('aria-hidden', 'true');
        const avatar = el('span', '', 'vinvite-avatar');
        avatar.append(ctx.badge('member', { member_id: c.member_id, display_name: c.display_name, avatar_hash: c.avatar_hash }), dot);
        row.append(box, avatar, copy);
        return row;
      }));
      if (!shown.length) list.append(el('p', candidates.length ? 'No one matches “' + search.value.trim() + '”.' : 'Everyone who can join is already here.', 'mgmt-note'));
    };
    const sync = () => {
      const send = dlg?.dialog.querySelector('[data-action="send-invite"]');
      if (send) { send.querySelector('span').textContent = sendLabel(); disable(send, picked.size ? null : 'Pick at least one member.'); }
    };
    search.oninput = draw;
    const linkRow = el('div', '', 'vinvite-link');
    const link = button('Invite new people with a link', 'btn ghost', () => { const from = opener; dlg?.close(); ctx.openLinkInvite(channelId, from); }, 'link');
    link.dataset.ctl = 'vinvite:link';
    if (!ctx.canLinkInvite()) disable(link, linkInviteReason());
    linkRow.append(link);
    dlg = openDialog({
      title: 'Invite to ' + room.name, opener, className: 'vinvite-dialog',
      lead: 'Each member gets an invite in your direct messages. Offline invites stay open for up to 12 hours or until you leave the channel.',
      body: [search, list, linkRow],
      actions: [{ label: 'Cancel', kind: 'cancel' }, { label: 'Invite', kind: 'primary', key: 'send-invite', disabled: 'Pick at least one member.', run: async (api) => {
        if (!picked.size) { api.error('Pick at least one member.'); return false; }
        await sendInvite(channelId, [...picked], api);
      } }],
      focus: () => search,
    });
    try {
      const r = await host('list_voice_invite_candidates', { channel_id: channelId });
      if (!dlg.dialog.open) return;
      candidates = r.candidates || [];
      draw();
      sync();
    } catch (e) { if (dlg.dialog.open) { list.replaceChildren(); dlg.error(errorText(e)); } }
  }
  // The room header's invite button (and the voice panel's): existing
  // members first, a link for new people second.
  function openInviteMenu(anchor, channelId, at = null) {
    const room = channelById(channelId);
    if (!room) return;
    const entries = [];
    entries.push({ symbol: 'users', label: 'Invite members to this voice channel', key: 'invite-members', popup: 'dialog', disabled: inviteVoiceBlock(channelId), run: (from) => openVoiceInvite(channelId, from) });
    entries.push({ symbol: 'link', label: 'Invite new people (link)', key: 'invite-link', popup: 'dialog',
      disabled: ctx.canLinkInvite() ? null : linkInviteReason(),
      run: (from) => ctx.openLinkInvite(channelId, from) });
    ctx.openMenu(anchor, at, 'Invite to ' + room.name, entries);
  }

  // The invitee's card: who, where, Join and Dismiss, and the time left.
  const inviteCards = new Map();
  let inviteRequest = 0;
  // Keep the delivery receipt in this tab, separate from the durable DM.
  // A reload can restore Join and the room mark without replaying the alert.
  function alreadyShown(ev) {
    try {
      const key = 'noise.voice-invites.seen.v1';
      const now = Date.now();
      const seen = JSON.parse(sessionStorage.getItem(key) || '{}');
      for (const id of Object.keys(seen)) if (seen[id] <= now) delete seen[id];
      const shown = seen[ev.invite_id] === ev.expires_at_ms;
      seen[ev.invite_id] = ev.expires_at_ms;
      sessionStorage.setItem(key, JSON.stringify(seen));
      return shown;
    } catch { return false; }
  }
  function inviteRoom(id) {
    const room = channelById(id);
    return room?.kind === 'voice' && room.accessible && (!state.loaded ||
      (canIn(id, 'view_channels') && canIn(id, 'connect_voice'))) ? room : null;
  }
  function inviteState(ev, own) {
    const room = inviteRoom(ev.room_id);
    if (!room) return 'Unavailable';
    if (!Number.isSafeInteger(ev.expires_at_ms) || ev.expires_at_ms <= Date.now()) return 'Expired';
    if (own) return 'Sent';
    const call = ctx.media()?.call;
    if (call?.connected && call.channel === ev.room_id) return 'Joined';
    if (ctx.store()?.offlineView || !navigator.onLine) return 'Offline';
    return inviteCards.get(ev.invite_id)?.channel === ev.room_id ? '' : 'No longer active';
  }
  async function joinInvitation(id) {
    const entry = inviteCards.get(id);
    if (!entry) return;
    // The inviter may have left or a different device dismissed it since
    // the card was drawn. Ask the same authority as offline delivery.
    let active;
    try {
      const { invites } = await host('list_voice_invites');
      active = invites.some((inv) => inv.invite_id === id && inv.channel_id === entry.channel);
    } catch {
      if (ctx.store()) ctx.status('Couldn’t check the invitation. Try again.');
      return;
    }
    if (!ctx.store() || inviteCards.get(id) !== entry) return;
    entry.remove();
    if (!active || !inviteRoom(entry.channel) || entry.expires <= Date.now()) {
      ctx.status('This invitation is no longer available.');
      return;
    }
    ctx.joinVoice(entry.channel);
  }
  function syncVoiceInviteMarks() {
    ctx.syncInviteRows?.();
    const activeChannels = new Set([...inviteCards.values()].map((e) => String(e.channel)));
    for (const btn of document.querySelectorAll('#channels [data-id]')) {
      btn.classList.toggle('has-voice-invite', activeChannels.has(btn.dataset.id));
    }
  }
  async function loadPendingVoiceInvites() {
    const request = ++inviteRequest;
    const store = ctx.store();
    try {
      const r = await host('list_voice_invites');
      if (!store || store !== ctx.store() || request !== inviteRequest || !Array.isArray(r?.invites)) return false;
      const pending = new Set(r.invites.map((inv) => inv.invite_id));
      for (const [id, entry] of inviteCards) {
        if (!pending.has(id) || !inviteRoom(entry.channel)) entry.remove();
      }
      for (const inv of r.invites) showVoiceInvite(inv);
      return true;
    } catch { return false; }
  }
  function formatInviteLeft(ms) {
    const s = Math.ceil(ms / 1000);
    if (s >= 3600) return 'Expires in ' + Math.ceil(s / 3600) + ' h';
    if (s >= 120) return 'Expires in ' + Math.ceil(s / 60) + ' min';
    return 'Expires in ' + s + ' s';
  }
  function showVoiceInvite(ev) {
    if (!Number.isSafeInteger(ev?.invite_id) || inviteCards.has(ev.invite_id)) return;
    const expires = ev.expires_at_ms;
    const room = inviteRoom(ev.channel_id)?.name;
    if (!room || !Number.isSafeInteger(expires) || expires <= Date.now()) return;
    if (alreadyShown(ev)) {
      const timer = setTimeout(remove, expires - Date.now());
      function remove() {
        clearTimeout(timer);
        inviteCards.delete(ev.invite_id);
        syncVoiceInviteMarks();
      }
      inviteCards.set(ev.invite_id, { remove, channel: ev.channel_id, expires });
      syncVoiceInviteMarks();
      return;
    }
    const who = ev.inviter_name || nameOf(ev.inviter_id);
    const card = el('aside', '', 'voice-invite-card');
    card.dataset.inviteId = String(ev.invite_id);
    if (ev.offline) card.dataset.offline = 'true';
    card.setAttribute('role', 'alertdialog');
    const titleId = 'vi-title-' + ev.invite_id;
    card.setAttribute('aria-labelledby', titleId);
    const avatar = el('span', '', 'vi-avatar');
    avatar.append(ctx.badge('member', memberById(ev.inviter_id) || { member_id: ev.inviter_id, display_name: who }, who));
    const copy = el('div', '', 'vi-copy');
    const title = el('p', '', 'vi-title');
    title.id = titleId;
    title.append(el('b', who), document.createTextNode(' invites you to '), el('b', room));
    const left = el('small', '', 'vi-left tabular');
    const bar = el('span', '', 'vi-bar');
    const fill = el('i');
    bar.append(fill);
    bar.setAttribute('aria-hidden', 'true');
    copy.append(title, left, bar);
    const actions = el('div', '', 'vi-actions');
    const join = button('Join', 'btn-accent', () => joinInvitation(ev.invite_id), 'vol');
    join.dataset.action = 'vi-join';
    const dismiss = button('Dismiss', '', async () => {
      dismiss.disabled = true;
      try {
        await host('decline_voice_invite', { invite_id: ev.invite_id });
        if (inviteCards.get(ev.invite_id)?.card === card) remove();
      } catch (error) {
        dismiss.disabled = false;
        if (ctx.store() && inviteCards.get(ev.invite_id)?.card === card) {
          ctx.status(errorText(error));
          loadPendingVoiceInvites();
        }
      }
    });
    dismiss.dataset.action = 'vi-dismiss';
    actions.append(join, dismiss);
    card.append(avatar, copy, actions);
    const total = Math.max(1000, expires - Date.now());
    const tick = () => {
      const ms = expires - Date.now();
      if (ms <= 0) { remove(); return; }
      left.textContent = formatInviteLeft(ms);
      fill.style.width = Math.max(0, Math.min(100, (ms / total) * 100)) + '%';
    };
    const timer = setInterval(tick, 1000);
    function remove() {
      clearInterval(timer);
      inviteCards.delete(ev.invite_id);
      syncVoiceInviteMarks();
      const had = card.contains(document.activeElement);
      card.remove();
      if (had) document.getElementById('message')?.focus({ preventScroll: true });
    }
    inviteCards.set(ev.invite_id, { card, remove, channel: ev.channel_id, expires });
    syncVoiceInviteMarks();
    appendToast(card, true);
    if (!ev.offline) ctx.onVoiceInvite?.({ invite_id: ev.invite_id, channel_id: ev.channel_id, inviter_id: ev.inviter_id, who, room });
    tick();
    ctx.announce?.(who + ' invites you to ' + room + '. Join or dismiss in the card at the bottom right.');
    // The invite itself rings and notifies (app.mjs notifyVoiceInvite); its DM row stays quiet.
  }
  // Joined the room another way: its invites go.
  function clearInvitesFor(channelId) {
    for (const entry of [...inviteCards.values()]) if (entry.channel === channelId) entry.remove();
  }
  function inviteDeclined(ev) {
    const room = channelById(ev.channel_id)?.name || 'voice';
    ctx.status(nameOf(ev.target_id) + ' dismissed your invite to ' + room + '.');
  }

  // ------------------------------------------------ the removal screen
  function removalScreen(ev) {
    const box = $('removed-screen');
    if (!box) return;
    const banned = ev?.action === 'banned';
    $('removed-title').textContent = (banned ? 'You were banned from ' : 'You were removed from ') + (ev?.serverName || 'this server');
    $('removed-detail').textContent = banned
      ? 'You can’t rejoin unless a moderator unbans you.'
      : 'You were kicked. You can rejoin with a new invite.';
    const reason = $('removed-reason');
    reason.hidden = !ev?.reason;
    reason.textContent = ev?.reason || '';
    $('removed-by').textContent = ev?.actorName ? 'By ' + ev.actorName : '';
    box.hidden = false;
    box.dataset.action = banned ? 'banned' : 'kicked';
    $('removed-ok')?.focus();
  }

  // ------------------------------------------------ channel and section permissions
  async function openOverrides({ kind, id, opener }) {
    const isChannel = kind === 'channel';
    const target = isChannel ? channelById(id) : (ctx.sections() || []).find((s) => s.section_id === id);
    if (!target) return;
    const label = isChannel ? (target.kind === 'voice' ? target.name : '#' + target.name) : target.name;
    let list, own, sectionRows = [];
    try {
      [list, own] = await Promise.all([roles(true), host(isChannel ? 'get_channel_overrides' : 'get_section_overrides', isChannel ? { channel_id: id } : { section_id: id })]);
    } catch (e) { ctx.status(errorText(e)); return; }
    // The section's overrides only show what this channel inherits: the host
    // refuses them to someone who can't see every channel in the section,
    // and the channel's own still open.
    let sectionHidden = false;
    if (isChannel && target.section_id != null) {
      try { sectionRows = (await host('get_section_overrides', { section_id: target.section_id })).overrides || []; }
      catch { sectionHidden = true; }
    }
    let rows = own.overrides || [];
    const everyone = everyoneRole(list);
    const ordered = [...list].sort((a, b) => b.position - a.position);
    const block = can('manage_channels') ? null : 'You need the Manage channels permission.';
    // The host's rules, so a control it would refuse is disabled with why:
    // a role or member must be below this member (@everyone is anyone's),
    // and allowing a permission, or lifting its deny, needs it here
    // (anti-escalation; the owner and administrators are exempt).
    const exempt = isOwner() || can('administrator');
    const targetBlock = (t) => {
      if (block || isOwner()) return block;
      if (t.target_type === 'role') {
        const r = list.find((x) => x.role_id === t.target_id);
        if (!r || r.is_everyone) return null;
        return r.position >= myHighest() ? 'You can only set overrides for roles below your highest role.' : null;
      }
      return hierarchyBlock(memberById(t.target_id));
    };
    const holds = (p) => exempt || (isChannel ? canIn(id, p) : can(p));
    const holdBlock = (p) => (holds(p) ? null : 'You can only allow ' + PERM_INFO[p][0].toLowerCase() + ' where you have it yourself.');
    const key = (t) => t.target_type + ':' + t.target_id;
    const rowFor = (t) => rows.find((r) => key(r) === key(t)) || { ...t, allow: [], deny: [] };
    let current = { target_type: 'role', target_id: everyone.role_id };
    let dlg = null;
    const body = el('div', '', 'ovr-body');
    // Quick private toggle: everyone denied View, chosen roles allowed.
    const priv = el('div', '', 'ovr-private');
    const isPrivate = () => rowFor({ target_type: 'role', target_id: everyone.role_id }).deny.includes('view_channels');
    const [privRow, privBox] = switchRow(isChannel ? 'Private channel' : 'Private section',
      isChannel ? 'Only the roles you pick (and admins) can see it.' : 'Only the roles you pick can see its channels, unless a channel says otherwise.', isPrivate(), async (on) => {
        const e = rowFor({ target_type: 'role', target_id: everyone.role_id });
        const deny = new Set(e.deny), allow = new Set(e.allow);
        if (on) { deny.add('view_channels'); allow.delete('view_channels'); } else deny.delete('view_channels');
        await save({ target_type: 'role', target_id: everyone.role_id }, allow, deny, privBox);
      });
    privBox.dataset.ctl = 'ovr:private';
    const syncPriv = () => disable(privBox, targetBlock({ target_type: 'role', target_id: everyone.role_id }) || (isPrivate() ? holdBlock('view_channels') : null));
    syncPriv();
    const who = el('div', '', 'ovr-who');
    priv.append(privRow, who);
    const drawWho = () => {
      who.hidden = !isPrivate();
      if (who.hidden) return;
      who.replaceChildren(el('span', 'Who can see it', 'mgmt-label'));
      const chips = el('div', '', 'mgmt-checklist is-inline');
      for (const role of ordered.filter((r) => !r.is_everyone)) {
        const row = el('label', '', 'mgmt-check');
        const box = el('input');
        box.type = 'checkbox';
        box.dataset.roleId = String(role.role_id);
        box.checked = rowFor({ target_type: 'role', target_id: role.role_id }).allow.includes('view_channels');
        disable(box, targetBlock({ target_type: 'role', target_id: role.role_id }) || (box.checked ? null : holdBlock('view_channels')));
        if (box.dataset.reason) row.title = box.dataset.reason;
        box.onchange = async () => {
          const r = rowFor({ target_type: 'role', target_id: role.role_id });
          const allow = new Set(r.allow), deny = new Set(r.deny);
          if (box.checked) { allow.add('view_channels'); deny.delete('view_channels'); } else allow.delete('view_channels');
          await save({ target_type: 'role', target_id: role.role_id }, allow, deny, box);
        };
        row.append(box, roleDot(role), el('span', role.name));
        chips.append(row);
      }
      if (!chips.childElementCount) chips.append(el('p', 'Create a role first, then pick it here.', 'mgmt-note'));
      who.append(chips);
    };
    // Whose overrides: everyone, the roles, and members.
    const pick = el('select');
    pick.dataset.ctl = 'ovr:target';
    pick.setAttribute('aria-label', 'Role or member');
    const drawPick = () => {
      const roleGroup = document.createElement('optgroup');
      roleGroup.label = 'Roles';
      for (const role of ordered) {
        const has = rows.some((r) => r.target_type === 'role' && r.target_id === role.role_id);
        roleGroup.append(new Option((role.is_everyone ? '@everyone' : role.name) + (has ? ' •' : ''), 'role:' + role.role_id));
      }
      const memberGroup = document.createElement('optgroup');
      memberGroup.label = 'Members';
      for (const m of ctx.members() || []) {
        const has = rows.some((r) => r.target_type === 'member' && r.target_id === m.member_id);
        memberGroup.append(new Option(m.display_name + (has ? ' •' : ''), 'member:' + m.member_id));
      }
      pick.replaceChildren(roleGroup, memberGroup);
      pick.value = key(current);
    };
    pick.onchange = () => { const [t, i] = pick.value.split(':'); current = { target_type: t, target_id: Number(i) }; drawGrid(); };
    const grid = el('div', '', 'ovr-grid');
    grid.setAttribute('role', 'group');
    // What a target has before this scope's overrides: the server's roles,
    // then (for a channel) its section's overrides.
    const inherited = (t) => {
      const ev = new Set(everyone.permissions);
      let base = new Set(ev);
      let roleIds = [];
      if (t.target_type === 'role' && t.target_id !== everyone.role_id) roleIds = [t.target_id];
      if (t.target_type === 'member') roleIds = memberById(t.target_id)?.role_ids || [];
      for (const rid of roleIds) for (const p of list.find((r) => r.role_id === rid)?.permissions || []) base.add(p);
      const source = new Map([...base].map((p) => [p, ev.has(p) ? '@everyone' : 'server roles']));
      if (base.has('administrator')) return { admin: true, value: () => true, source: () => 'administrator' };
      if (isChannel && sectionRows.length) {
        const apply = (r, why) => { if (!r) return; for (const p of r.deny) { base.delete(p); source.set(p, why); } for (const p of r.allow) { base.add(p); source.set(p, why); } };
        const sec = (k) => sectionRows.find((r) => key(r) === k);
        apply(sec('role:' + everyone.role_id), 'section');
        if (t.target_type !== 'role' || t.target_id !== everyone.role_id) {
          const rs = roleIds.map((rid) => sec('role:' + rid)).filter(Boolean);
          const allow = new Set(rs.flatMap((r) => r.allow)), deny = new Set(rs.flatMap((r) => r.deny).filter((p) => !allow.has(p)));
          apply({ allow: [...allow], deny: [...deny] }, 'section');
          if (t.target_type === 'member') apply(sec('member:' + t.target_id), 'section');
        }
      }
      return { admin: false, value: (p) => base.has(p), source: (p) => source.get(p) || 'server' };
    };
    const drawGrid = () => {
      const r = rowFor(current);
      const inh = inherited(current);
      const tb = targetBlock(current);
      const who = current.target_type === 'role' ? (current.target_id === everyone.role_id ? '@everyone' : list.find((x) => x.role_id === current.target_id)?.name) : nameOf(current.target_id);
      grid.setAttribute('aria-label', 'Permissions for ' + who);
      grid.replaceChildren();
      for (const p of CHANNEL_PERMS) {
        const [name, hint] = PERM_INFO[p];
        const row = el('div', '', 'ovr-row');
        row.dataset.perm = p;
        const copy = el('div', '', 'ovr-copy');
        const has = inh.value(p);
        copy.append(el('b', name), el('small', hint), el('small', 'Inherited: ' + (has ? 'allowed' : 'denied') + ' (' + inh.source(p) + ')', 'ovr-inherited' + (has ? ' is-allowed' : ' is-denied')));
        const seg = el('div', '', 'ovr-seg');
        seg.setAttribute('role', 'radiogroup');
        seg.setAttribute('aria-label', name + ' for ' + who);
        const value = r.allow.includes(p) ? 'allow' : r.deny.includes(p) ? 'deny' : 'inherit';
        for (const [v, text, sym] of [['deny', 'Deny', 'x'], ['inherit', 'Inherit', 'minus'], ['allow', 'Allow', 'check']]) {
          const b = button(text, 'ovr-opt is-' + v, null, sym);
          b.setAttribute('role', 'radio');
          b.setAttribute('aria-checked', String(v === value));
          b.tabIndex = v === value ? 0 : -1;
          b.dataset.value = v;
          b.dataset.ctl = 'ovr:' + p + ':' + v;
          disable(b, tb || (v !== value && (v === 'allow' || value === 'deny') ? holdBlock(p) : null));
          b.onclick = async () => {
            if (v === value) return;
            const allow = new Set(r.allow), deny = new Set(r.deny);
            allow.delete(p); deny.delete(p);
            if (v === 'allow') allow.add(p);
            if (v === 'deny') deny.add(p);
            await save(current, allow, deny, b);
          };
          b.onkeydown = (e) => {
            const opts = [...seg.children];
            const at = opts.indexOf(b);
            const step = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? 1 : e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -1 : 0;
            if (!step) return;
            e.preventDefault();
            opts[(at + step + opts.length) % opts.length].click();
          };
          seg.append(b);
        }
        row.append(copy, seg);
        if (inh.admin) row.title = 'Administrators have every permission whatever the overrides say.';
        grid.append(row);
      }
      const clear = button('Clear overrides for ' + who, 'btn ghost', () => save(current, new Set(), new Set(), clear), 'x');
      clear.dataset.ctl = 'ovr:clear';
      disable(clear, tb || (r.allow.length || r.deny.length ? null : 'Nothing set for ' + who + '.') || (r.deny.map(holdBlock).find(Boolean) ?? null));
      if (tb) grid.prepend(el('p', tb, 'mgmt-note is-warn'));
      grid.append(clear);
    };
    async function save(t, allow, deny, control) {
      const fields = { target_type: t.target_type, target_id: t.target_id, allow: CHANNEL_PERMS.filter((p) => allow.has(p)), deny: CHANNEL_PERMS.filter((p) => deny.has(p)) };
      if (control) control.disabled = true;
      try {
        await host(isChannel ? 'set_channel_overrides' : 'set_section_overrides', { ...(isChannel ? { channel_id: id } : { section_id: id }), ...fields });
        dlg?.error('');
        rows = rows.filter((r) => key(r) !== key(t));
        if (fields.allow.length || fields.deny.length) rows.push({ ...fields });
        changed();
      } catch (e) { dlg?.error(errorText(e)); }
      privBox.checked = isPrivate();
      syncPriv();
      const focusCtl = document.activeElement?.dataset?.ctl;
      drawWho(); drawPick(); drawGrid();
      if (focusCtl) dlg?.dialog.querySelector('[data-ctl="' + focusCtl + '"]')?.focus();
      else if (control?.dataset.ctl) dlg?.dialog.querySelector('[data-ctl="' + control.dataset.ctl + '"]')?.focus();
    }
    drawWho(); drawPick(); drawGrid();
    const priority = isChannel ? 'Channel overrides take priority over the section and server roles.'
      : 'Channels inherit these permissions unless they have their own overrides.';
    pick.title = '• marks a role or member with overrides here. ' + priority;
    const pickRow = field('Overrides for', pick, pick.title);
    pickRow.querySelector('small').hidden = true;
    body.append(priv, pickRow, grid);
    dlg = openDialog({
      title: 'Permissions · ' + label, opener, className: 'ovr-dialog',
      lead: sectionHidden ? 'Section overrides are hidden because you can’t see every channel in it.' : '',
      body: [body], actions: [{ label: 'Done', kind: 'cancel' }],
      focus: () => privBox.disabled ? pick : privBox,
    });
  }

  // ------------------------------------------------ channel list management
  const manage = () => can('manage_channels');
  const manageBlock = () => (manage() ? null : 'You need the Manage channels permission.');
  // The host's siblings of a channel (its section, or the unsectioned ones),
  // in their order.
  const siblings = (sectionId) => (ctx.channels() || []).filter((c) => (c.section_id ?? null) === (sectionId ?? null)).sort(sortByPosition);
  // The ones a channel moves among by a step, as the list shows them: the
  // unsectioned are drawn in a Text and a Voice group, so there its kind's.
  const neighbours = (c) => siblings(c.section_id).filter((x) => c.section_id != null || x.kind === c.kind);
  async function reorder(sectionId, ids, what) {
    try { await host('reorder_channels', { section_id: sectionId ?? null, channel_ids: ids }); ctx.status(what); ctx.refresh(); }
    catch (e) { ctx.status(errorText(e)); }
  }
  function moveStep(c, step) {
    const near = neighbours(c);
    const at = near.findIndex((x) => x.channel_id === c.channel_id);
    const other = near[at + step];
    if (at < 0 || !other) return;
    // Swapped with the one it passes in the host's whole list.
    const ids = siblings(c.section_id).map((x) => x.channel_id);
    const i = ids.indexOf(c.channel_id), j = ids.indexOf(other.channel_id);
    [ids[i], ids[j]] = [ids[j], ids[i]];
    return reorder(c.section_id, ids, (c.kind === 'voice' ? c.name : '#' + c.name) + ' moved ' + (step < 0 ? 'up.' : 'down.'));
  }
  // What a move does and does not do: the host keeps who may see the channel
  // as it was and never adopts the destination section's grants for it.
  const MOVE_KEEPS_ACCESS = 'Existing channel access is kept; the new section’s access isn’t applied.';
  async function moveChannel(c, sectionId, position = undefined) {
    try {
      // No position: the end (the host clamps it; this host also needs one).
      await host('move_channel', { channel_id: c.channel_id, section_id: sectionId ?? null, position: position ?? 9999 });
      const s = sectionId == null ? 'no section' : (ctx.sections() || []).find((x) => x.section_id === sectionId)?.name || 'the section';
      ctx.status((c.kind === 'voice' ? c.name : '#' + c.name) + ' moved to ' + s + '. Existing channel access was kept.');
      ctx.refresh();
    } catch (e) { ctx.status(errorText(e)); }
  }
  // Channel menu entries (the channel's right-click menu), after
  // notifications. `view` 'section' lists where to move it.
  function channelEntries(c) {
    if (!c || c.isDm || c.peer_id != null) return [];
    const block = manageBlock();
    if (block && !can('manage_roles')) return [];
    const list = neighbours(c);
    const at = list.findIndex((x) => x.channel_id === c.channel_id);
    const permissions = from => openOverrides({ kind: 'channel', id: c.channel_id, opener: from });
    if (block) return [{ symbol:'shield', label:'Permissions…', key:'permissions', popup:'dialog', run:permissions }];
    const move = from => ctx.openMenu(from, null, 'Move ' + c.name, [
      { symbol:'right', label:'Move to section', key:'move-section', popup:'menu', run: anchor => openSectionMenu(c, anchor) },
      { symbol:'up', label:'Move up', key:'move-up', disabled:at <= 0 ? 'Already at the top of its section.' : null, run: () => moveStep(c, -1) },
      { symbol:'down', label:'Move down', key:'move-down', disabled:at < 0 || at >= list.length - 1 ? 'Already at the bottom of its section.' : null, run: () => moveStep(c, 1) },
    ]);
    return [
      { symbol:'edit', label:'Edit channel…', key:'edit', popup:'dialog', run: from => editChannel(c, from, permissions) },
      { symbol:'up', label:'Move', key:'move', popup:'menu', run:move },
      'sep', { symbol:'trash', label:'Delete channel', key:'delete', popup:'dialog', danger:true, run: from => deleteChannel(c, from) },
    ];
  }
  function openSectionMenu(c, anchor) {
    const sections = [...(ctx.sections() || [])].sort((a, b) => (a.position ?? 0) - (b.position ?? 0));
    const note = el('p', MOVE_KEEPS_ACCESS, 'mgmt-note menu-note');
    note.dataset.key = 'move-access-note';
    ctx.openMenu(anchor, null, 'Move ' + c.name + ' to', [
      note,
      { symbol: (c.section_id ?? null) === null ? 'check' : 'minus', label: 'No section', key: 'section:none', disabled: (c.section_id ?? null) === null ? 'It has no section now.' : null, run: () => moveChannel(c, null) },
      ...sections.map((s) => ({ symbol: s.section_id === c.section_id ? 'check' : 'right', label: s.name, key: 'section:' + s.section_id,
        disabled: s.section_id === c.section_id ? 'It is in ' + s.name + ' now.' : null, run: () => moveChannel(c, s.section_id) })),
    ]);
  }
  function editChannel(c, opener, permissions) {
    const id = c.channel_id;
    const name = input(c.name, { maxLength:64, required:true });
    const topic = el('textarea');
    topic.maxLength = 120;
    topic.rows = 2;
    topic.value = c.topic || '';
    const file = el('input');
    file.type = 'file';
    file.accept = 'image/png,image/jpeg,image/webp';
    file.className = 'sr-only';
    file.tabIndex = -1;
    const preview = el('span', '', 'picture-preview');
    preview.append(ctx.badge('channel', c));
    const state = el('small', c.icon_hash ? 'Custom icon' : 'Using the default icon', 'mgmt-hint');
    state.setAttribute('role', 'status');
    let picked = null, encoding = false;
    let savedName = c.name, savedTopic = c.topic || '';
    const choose = button('Choose image…', 'btn', () => file.click(), 'image');
    const reset = button('Use default', 'btn', () => {
      picked = '';
      file.value = '';
      state.textContent = 'Default icon selected';
    });
    const row = el('div', '', 'mgmt-icon-row');
    row.append(preview, choose, file, reset);
    const save = async api => {
      if (encoding) { api.error('Wait for the image to load.'); return false; }
      const nextName = name.value.trim(), nextTopic = topic.value.trim();
      if (!nextName) { api.error('Enter a channel name.'); name.focus(); return false; }
      if (!manage() || !channelById(id)) { api.error('This channel can’t be edited now.'); return false; }
      // The server saves one field at a time. On partial failure retain the
      // draft and retry only the fields that did not finish.
      name.readOnly = topic.readOnly = choose.disabled = reset.disabled = true;
      try {
        if (nextName !== savedName) {
          await host('rename_channel', { channel_id:id, name:nextName });
          savedName = nextName;
        }
        if (nextTopic !== savedTopic) {
          await host('set_channel_topic', { channel_id:id, topic:nextTopic || null });
          savedTopic = nextTopic;
        }
        if (picked !== null) {
          await host('set_channel_icon', { channel_id:id, rgba:picked });
          picked = null;
        }
        ctx.announce('Channel saved.');
      } finally {
        name.readOnly = topic.readOnly = choose.disabled = reset.disabled = false;
        ctx.refresh();
      }
    };
    const dlg = openDialog({ title:'Edit ' + (c.kind === 'voice' ? c.name : '#' + c.name), opener,
      body:[field('Name', name), field('Topic', topic), row, state],
      actions:[{ label:'Cancel', kind:'cancel' }, { label:'Permissions…', key:'permissions', run: api => {
        if (encoding || name.value !== savedName || topic.value !== savedTopic || picked !== null) {
          api.error('Save your changes before editing permissions.');
          return false;
        }
        api.close();
        permissions(opener);
        return false;
      } }, { label:'Save', kind:'primary', key:'save-channel', run:save }],
      focus:() => { name.select(); return name; } });
    file.onchange = async () => {
      const f = file.files[0];
      if (!f) return;
      encoding = choose.disabled = reset.disabled = true;
      try {
        picked = await ctx.encodePicture(f);
        state.textContent = 'Selected · ' + (f.name || 'image');
        dlg.error('');
      } catch (e) {
        picked = null;
        state.textContent = 'Icon unchanged';
        dlg.error(e.message);
      } finally { encoding = choose.disabled = reset.disabled = false; }
    };
  }
  async function deleteChannel(c, opener) {
    let first;
    try { first = await host('delete_channel', { channel_id: c.channel_id }); }
    catch (e) { ctx.status(errorText(e)); return; }
    const n = first.message_count || 0, f = first.attachment_count || 0;
    const what = (n ? n + (n === 1 ? ' message' : ' messages') : 'no messages') + (f ? ' and ' + f + (f === 1 ? ' attachment' : ' attachments') : '');
    const label = c.kind === 'voice' ? c.name : '#' + c.name;
    openDialog({ title: 'Delete ' + label + '?', opener, className: 'mod-dialog',
      lead: label + ' has ' + what + '. Deleting it removes ' + (n || f ? 'them' : 'it') + ' for everyone. This can’t be undone.',
      actions: [{ label: 'Cancel', kind: 'cancel' }, { label: 'Delete channel', kind: 'danger', key: 'delete-channel', run: async () => {
        await host('delete_channel', { channel_id: c.channel_id, confirm_token: first.confirm_token });
        ctx.status(label + ' deleted.');
        ctx.refresh();
      } }] });
  }
  function createChannel({ sectionId = null, kind = 'text', opener }) {
    const name = input('', { maxLength: 64, required: true, placeholder: kind === 'voice' ? 'Game night' : 'new-channel' });
    const kinds = el('div', '', 'seg2 mgmt-seg');
    kinds.setAttribute('role', 'radiogroup');
    kinds.setAttribute('aria-label', 'Channel type');
    for (const [v, text, sym] of [['text', 'Text', 'hash'], ['voice', 'Voice', 'vol']]) {
      const l = el('label');
      const r = el('input');
      r.type = 'radio'; r.name = 'mgmt-kind'; r.value = v; r.checked = v === kind;
      const s = el('span');
      s.append(icon(sym, 0, 'xs'), document.createTextNode(text));
      l.append(r, s);
      kinds.append(l);
    }
    const sections = [...(ctx.sections() || [])].sort((a, b) => (a.position ?? 0) - (b.position ?? 0));
    const where = el('select');
    where.append(new Option('No section', ''), ...sections.map((s) => new Option(s.name, s.section_id)));
    where.value = sectionId == null ? '' : String(sectionId);
    const [privRow, privBox] = switchRow('Private', 'Only the roles you pick (and admins) can see it.', false, (on) => { who.hidden = !on; });
    const who = el('div', '', 'mgmt-checklist is-inline');
    who.hidden = true;
    who.setAttribute('aria-label', 'Roles that can see it');
    rolesCache && drawWho(rolesCache);
    roles().then(drawWho).catch(() => {});
    function drawWho(list) {
      who.replaceChildren(...list.filter((r) => !r.is_everyone).sort((a, b) => b.position - a.position).map((role) => {
        const row = el('label', '', 'mgmt-check');
        const box = el('input');
        box.type = 'checkbox';
        box.dataset.roleId = String(role.role_id);
        // The host lets a member give access only to roles below them.
        disable(box, isOwner() || role.position < myHighest() ? null : 'You can only give access to roles below your highest role.');
        if (box.dataset.reason) row.title = box.dataset.reason;
        row.append(box, roleDot(role), el('span', role.name));
        return row;
      }));
    }
    openDialog({ title: 'Create channel', opener, body: [field('Name', name), field('Type', kinds), field('Section', where), privRow, who],
      actions: [{ label: 'Cancel', kind: 'cancel' }, { label: 'Create channel', kind: 'primary', key: 'create-channel', run: async () => {
        const v = name.value.trim();
        if (!v) throw Error('invalid_input:name');
        const k = kinds.querySelector('input:checked')?.value || 'text';
        // Private: the host denies @everyone and keeps the creator's own
        // access (a member override), so the roles can be added after.
        const made = await host('create_channel', { name: v, kind: k, private: privBox.checked, section_id: Number(where.value) || null });
        const missed = [];
        let why = null;
        if (privBox.checked) for (const box of who.querySelectorAll('input:checked')) {
          try { await host('set_channel_overrides', { channel_id: made.channel_id, target_type: 'role', target_id: Number(box.dataset.roleId), allow: ['view_channels'], deny: [] }); }
          catch (e) { missed.push(box.closest('label')?.textContent || 'a role'); why = e; }
        }
        const label = k === 'voice' ? v : '#' + v;
        ctx.status(missed.length ? label + ' created, but ' + listFormat(missed) + (missed.length === 1 ? ' wasn’t' : ' weren’t') + ' given access: ' + errorText(why) + ' Set it in its Permissions.' : label + ' created.');
        await ctx.refresh();
        changed();
        const c = channelById(made.channel_id);
        if (c) ctx.openChannel(c);
      } }], focus: () => name });
  }
  function createSection(opener) {
    const name = input('', { maxLength: 64, required: true, placeholder: 'Games' });
    openDialog({ title: 'Create section', opener, body: [field('Name', name)],
      actions: [{ label: 'Cancel', kind: 'cancel' }, { label: 'Create section', kind: 'primary', key: 'create-section', run: async () => {
        const v = name.value.trim();
        if (!v) throw Error('invalid_input:name');
        await host('create_section', { name: v });
        ctx.status('Section ' + v + ' created.');
        ctx.refresh();
      } }], focus: () => name });
  }
  function renameSection(s, opener) {
    const name = input(s.name, { maxLength: 64, required: true });
    openDialog({ title: 'Rename section', opener, body: [field('Name', name)],
      actions: [{ label: 'Cancel', kind: 'cancel' }, { label: 'Rename', kind: 'primary', key: 'rename-section', run: async () => {
        const v = name.value.trim();
        if (!v) throw Error('invalid_input:name');
        if (v !== s.name) await host('rename_section', { section_id: s.section_id, name: v });
        ctx.announce('Section renamed to ' + v + '.');
        ctx.refresh();
      } }], focus: () => { name.select(); return name; } });
  }
  function deleteSection(s, opener) {
    const n = siblings(s.section_id).length;
    openDialog({ title: 'Delete ' + s.name + '?', opener, className: 'mod-dialog',
      lead: n ? 'Its ' + (n === 1 ? 'channel moves' : n + ' channels move') + ' to no section; ' + (n === 1 ? 'it keeps' : 'they keep') + ' their history. The section’s permission overrides go.' : 'It has no channels. Its permission overrides go.',
      actions: [{ label: 'Cancel', kind: 'cancel' }, { label: 'Delete section', kind: 'danger', key: 'delete-section', run: async () => {
        await host('delete_section', { section_id: s.section_id });
        ctx.status('Section ' + s.name + ' deleted.');
        ctx.refresh();
      } }] });
  }
  function moveSection(s, step) {
    const list = [...(ctx.sections() || [])].sort((a, b) => (a.position ?? 0) - (b.position ?? 0));
    const at = list.findIndex((x) => x.section_id === s.section_id);
    const to = at + step;
    if (at < 0 || to < 0 || to >= list.length) return;
    const ids = list.map((x) => x.section_id);
    ids.splice(at, 1);
    ids.splice(to, 0, s.section_id);
    return reorderSections(ids, s.name + ' moved ' + (step < 0 ? 'up.' : 'down.'));
  }
  async function reorderSections(ids, what) {
    try { await host('reorder_sections', { section_ids: ids }); ctx.status(what); ctx.refresh(); }
    catch (e) { ctx.status(errorText(e)); }
  }
  function sectionEntries(spec) {
    const block = manageBlock();
    if (block && !can('manage_roles')) return [];
    const s = spec.section_id != null ? (ctx.sections() || []).find((x) => x.section_id === spec.section_id) : null;
    const e = [];
    if (!block) e.push({ symbol: 'plus', label: 'Create channel', key: 'create-channel', popup: 'dialog', run: (from) => createChannel({ sectionId: spec.section_id ?? null, kind: spec.kind || 'text', opener: from }) });
    if (!s) {
      if (!block) e.push({ symbol: 'plus', label: 'Create section', key: 'create-section', popup: 'dialog', run: (from) => createSection(from) });
      return e;
    }
    const list = [...(ctx.sections() || [])].sort((a, b) => (a.position ?? 0) - (b.position ?? 0));
    const at = list.findIndex((x) => x.section_id === s.section_id);
    if (!block) {
      e.push({ symbol: 'plus', label: 'Create section', key: 'create-section', popup: 'dialog', run: from => createSection(from) });
      e.push({ symbol: 'edit', label: 'Rename', key: 'rename-section', popup: 'dialog', run: (from) => renameSection(s, from) });
      e.push({ symbol: 'up', label: 'Move', key: 'move', popup: 'menu', run: from => ctx.openMenu(from, null, 'Move ' + s.name, [
        { symbol: 'up', label: 'Move up', key: 'section-up', disabled: at <= 0 ? 'Already the first section.' : null, run: () => moveSection(s, -1) },
        { symbol: 'down', label: 'Move down', key: 'section-down', disabled: at >= list.length - 1 ? 'Already the last section.' : null, run: () => moveSection(s, 1) },
      ]) });
    }
    e.push({ symbol: 'shield', label: 'Permissions', key: 'permissions', popup: 'dialog', run: (from) => openOverrides({ kind: 'section', id: s.section_id, opener: from }) });
    if (!block) e.push('sep', { symbol: 'trash', label: 'Delete section', key: 'delete-section', popup: 'dialog', danger: true, run: (from) => deleteSection(s, from) });
    return e;
  }
  // The channel list's section heading: its "+" and its menu.
  function decorateSection(node, heading, spec) {
    if (spec.dm) return;
    const block = manageBlock();
    heading.addEventListener('contextmenu', (e) => {
      const entries = sectionEntries(spec);
      if (!entries.length) return;
      e.preventDefault();
      e.stopPropagation();
      ctx.openMenu(heading.querySelector('.sec-toggle') || heading, { x: e.clientX, y: e.clientY }, spec.name, entries);
    });
    if (block) return;
    const add = button('', 'icon-button sec-add', (e) => { e.stopPropagation(); createChannel({ sectionId: spec.section_id ?? null, kind: spec.kind || 'text', opener: add }); }, 'plus');
    add.setAttribute('aria-label', 'Create channel in ' + spec.name);
    add.title = 'Create channel';
    add.setAttribute('aria-haspopup', 'dialog');
    add.dataset.ctl = 'sec-add:' + (spec.section_id ?? spec.kind);
    heading.append(add);
    // Drag: a section by its heading (sections reorder), a channel onto a
    // heading (to the end of that section).
    if (spec.section_id != null) {
      heading.draggable = true;
      heading.dataset.sectionId = String(spec.section_id);
      heading.ondragstart = (e) => { drag = { section: spec.section_id }; e.dataTransfer.effectAllowed = 'move'; e.dataTransfer.setData('text/plain', 'section:' + spec.section_id); node.classList.add('is-dragging'); };
      heading.ondragend = () => { drag = null; node.classList.remove('is-dragging'); clearDrop(); };
    }
    // A section dropped on a heading's lower half goes after it (so a
    // section can reach the last place).
    heading.ondragover = (e) => {
      if (!drag) return;
      if (drag.section != null && (spec.section_id == null || drag.section === spec.section_id)) return;
      e.preventDefault();
      clearDrop();
      const r = heading.getBoundingClientRect();
      // After: marked at the foot of the whole section it goes after.
      if (drag.section != null && e.clientY > r.top + r.height / 2) node.classList.add('drop-after');
      else heading.classList.add(drag.section != null ? 'drop-before' : 'drop-into');
    };
    heading.ondragleave = () => { heading.classList.remove('drop-before', 'drop-into'); node.classList.remove('drop-after'); };
    heading.ondrop = (e) => {
      e.preventDefault();
      const below = node.classList.contains('drop-after');
      const d = drag;
      clearDrop();
      if (!d) return;
      if (d.section != null) {
        const ids = [...(ctx.sections() || [])].sort((a, b) => (a.position ?? 0) - (b.position ?? 0)).map((s) => s.section_id).filter((x) => x !== d.section);
        ids.splice(ids.indexOf(spec.section_id) + (below ? 1 : 0), 0, d.section);
        reorderSections(ids, 'Section order saved.');
      } else if (d.channel != null) {
        const c = channelById(d.channel);
        if (c) moveChannel(c, spec.section_id ?? null, 0);
      }
    };
  }
  let drag = null;
  const clearDrop = () => document.querySelectorAll('#channels .drop-before, #channels .drop-after, #channels .drop-into').forEach((n) => n.classList.remove('drop-before', 'drop-after', 'drop-into'));
  // A channel row: draggable within and across sections.
  function decorateChannel(row, c) {
    if (!manage() || !c || c.isDm) return;
    row.draggable = true;
    row.addEventListener('dragstart', (e) => { drag = { channel: c.channel_id }; e.dataTransfer.effectAllowed = 'move'; e.dataTransfer.setData('text/plain', 'channel:' + c.channel_id); row.classList.add('is-dragging'); });
    row.addEventListener('dragend', () => { drag = null; row.classList.remove('is-dragging'); clearDrop(); });
    row.addEventListener('dragover', (e) => {
      if (!drag || drag.channel == null || drag.channel === c.channel_id) return;
      e.preventDefault();
      const r = row.getBoundingClientRect();
      const below = e.clientY > r.top + r.height / 2;
      clearDrop();
      row.classList.add(below ? 'drop-after' : 'drop-before');
    });
    row.addEventListener('dragleave', () => row.classList.remove('drop-before', 'drop-after'));
    row.addEventListener('drop', (e) => {
      e.preventDefault();
      const below = row.classList.contains('drop-after');
      const d = drag;
      clearDrop();
      if (!d || d.channel == null || d.channel === c.channel_id) return;
      const moving = channelById(d.channel);
      if (!moving) return;
      const list = siblings(c.section_id).filter((x) => x.channel_id !== moving.channel_id);
      const position = list.findIndex((x) => x.channel_id === c.channel_id) + (below ? 1 : 0);
      if ((moving.section_id ?? null) === (c.section_id ?? null)) {
        const ids = list.map((x) => x.channel_id);
        ids.splice(position, 0, moving.channel_id);
        reorder(c.section_id, ids, (moving.kind === 'voice' ? moving.name : '#' + moving.name) + ' moved.');
      } else moveChannel(moving, c.section_id ?? null, position);
    });
  }
  // The foot of the channel list: Create section.
  function listFooter() {
    if (!manage() || ctx.sections().length > 1) return null;
    const b = button('Create section', 'channels-create-section', (e) => createSection(e.currentTarget), 'plus');
    b.dataset.ctl = 'channels:create-section';
    b.setAttribute('aria-haspopup', 'dialog');
    return b;
  }

  function linkInviteReason() {
    return 'You need the Create invites permission and an account to make invite links.';
  }
  return {
    linkInviteReason,
    state, loadPermissions, reset, can, canIn, isOwner, hierarchyBlock,
    renderRoles, renderBans, openMemberRoles,
    memberEntries, memberTools, openKick, openBan,
    canInviteVoice, inviteVoiceBlock, openVoiceInvite, openInviteMenu, clearInvitesFor, inviteDeclined, sendInvite, loadPendingVoiceInvites, syncVoiceInviteMarks,
    inviteState, joinInvitation, hasPendingInvites: () => inviteCards.size > 0,
    removalScreen, openOverrides,
    channelEntries, sectionEntries, decorateSection, decorateChannel, decorateOccupant, listFooter, createChannel, createSection,
  };
}
