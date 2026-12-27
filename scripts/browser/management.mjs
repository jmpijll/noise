// Roles, moderation, voice invites and channel management (rc.4 package D).
// Runs headless against a real debug host with the demo seed.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/management.mjs [--binary path] [--shots dir] [--before]
//
// Covers: the Roles & permissions page (create, rename, recolour, reorder by
// drag and by Alt ↑/↓, permission switches, members, delete; the everyone
// role kept); a permission change reaching a second client live (Send
// messages off: the composer says why); a private channel through overrides;
// kick, ban and unban with the removed member's own screen; a server mute
// seen by the muted member and by others; disconnect; a voice invite card
// (Dismiss tells the inviter, Join joins); channel and section create,
// rename, move, reorder (drag and keyboard) and the two-step delete; and
// what a member without permissions sees. --shots writes screenshots at
// 1440 × 900, 820 × 560 and 390 × 844; --before only takes the shots that
// exist on a client without these surfaces.
import { mkdir, writeFile } from 'node:fs/promises';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, wait } from './util.mjs';

const arg = (name) => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : undefined; };
const shotDir = arg('--shots');
const before = process.argv.includes('--before');
if (shotDir) await mkdir(shotDir, { recursive: true });

const { until, waitFor } = poller(60);
async function press(b, key, { modifiers = 0 } = {}) {
  const keyCode = { Enter: 13, Escape: 27, ArrowDown: 40, ArrowUp: 38, Tab: 9 }[key] ?? key.toUpperCase().charCodeAt(0);
  const base = { key, code: key, windowsVirtualKeyCode: keyCode, nativeVirtualKeyCode: keyCode, modifiers };
  await b.send('Input.dispatchKeyEvent', { type: 'keyDown', ...base, ...(key === 'Enter' ? { text: '\r' } : {}) });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', ...base });
}
const ALT = 1;
// Right-click an element: the page's own contextmenu handlers run.
const contextMenu = (b, sel) => b.evaluate(`(() => { const el = ${q(sel)}; if (!el) throw Error('missing ' + ${JSON.stringify(sel)});
  const r = el.getBoundingClientRect(); el.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: r.left + 8, clientY: r.top + r.height / 2, button: 2 })); })()`);
// HTML drag and drop, as the browser fires it, onto the lower or upper half.
const drag = (b, from, to, below = false) => b.evaluate(`(() => {
  const a = ${q(from)}, t = ${q(to)};
  if (!a || !t) throw Error('missing drag ends');
  const dt = new DataTransfer();
  const r = t.getBoundingClientRect();
  const at = { bubbles: true, cancelable: true, dataTransfer: dt, clientX: r.left + 10, clientY: r.top + (${below} ? r.height - 3 : 3) };
  a.dispatchEvent(new DragEvent('dragstart', at));
  t.dispatchEvent(new DragEvent('dragenter', at));
  t.dispatchEvent(new DragEvent('dragover', at));
  t.dispatchEvent(new DragEvent('drop', at));
  a.dispatchEvent(new DragEvent('dragend', at));
})()`);
const setValue = (b, sel, v) => b.evaluate(`(() => { const el = ${q(sel)}; if (!el) throw Error('missing ' + ${JSON.stringify(sel)}); el.value = ${JSON.stringify(v)}; el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); })()`);
const dialogOpen = (b) => b.evaluate("!!document.querySelector('#mgmt-dialog')?.open");
// Clicks a dialog action and, unless the dialog is meant to stay (`stays`),
// waits for it to close. The host can show the result before the action is
// done, and every dialog shares one element: a late close would shut the next.
const dialogAction = async (b, key, { stays = false } = {}) => {
  await waitFor(b, 'dialog ' + key, `!!${q('#mgmt-dialog[open] button[data-action="' + key + '"]:not(:disabled)')}`);
  await click(b, '#mgmt-dialog[open] button[data-action="' + key + '"]');
  if (stays) return;
  try { await waitFor(b, 'dialog closed after ' + key, "!document.querySelector('#mgmt-dialog')?.open"); }
  catch (e) { throw Error(e.message + ' ' + await b.evaluate("document.querySelector('#mgmt-error')?.textContent || ''")); }
};
const menuItem = async (b, key, menu = '#context-menu') => { await waitFor(b, 'menu item ' + key, `!!${q(menu + ' [data-key="' + key + '"]')}`); await click(b, menu + ' [data-key="' + key + '"]'); };
const menuKeys = (b, menu = '#context-menu') => b.evaluate(`[...document.querySelectorAll('${menu} [data-key]')].map((x) => x.dataset.key + (x.getAttribute('aria-disabled') === 'true' ? '!' : ''))`);
// Where the actions are (W207, W210, W217): a channel's name, topic, icon and
// permissions sit in Edit channel, its moves under Move; a section's moves under
// Move; a person's permission-checked actions under Moderate.
const openChannelPermissions = async (b, row) => {
  await contextMenu(b, row);
  await menuItem(b, 'edit', '#notify-menu');
  await dialogAction(b, 'permissions', { stays: true });
  await waitFor(b, 'overrides dialog', "!!document.querySelector('#mgmt-dialog[open] [data-ctl=\"ovr:private\"]')");
};
const submenu = async (b, parent, menu, label) => {
  await menuItem(b, parent, menu);
  await waitFor(b, label + ' submenu', `document.querySelector('#context-menu').matches(':popover-open') && document.querySelector('#context-menu').getAttribute('aria-label') === ${JSON.stringify(label)}`);
};
const closeMenus = (b) => b.evaluate("for (const id of ['context-menu', 'notify-menu']) { try { const m = document.getElementById(id); if (m.matches(':popover-open')) m.hidePopover(); } catch {} } void 0");

// A member's right-click menu in the member list, for that member (never a
// menu left open from before).
async function memberMenu(b, key) {
  const name = { jamie: 'Jamie', theo: 'Theo', rik: 'Rik', sanne: 'Sanne', mara: 'Mara', jules: 'Jules' }[key];
  const row = '#people [data-ctl="member:' + h.members[key].member_id + ':row"]';
  await closeMenus(b);
  await waitFor(b, 'menu closed', "!document.querySelector('#context-menu').matches(':popover-open')");
  // The member list is beside text channels: back to #general first.
  if (!(await b.evaluate(`!!${q(row)}?.checkVisibility()`))) await click(b, channelRow(1));
  // Not online here yet: under Offline, which may be folded ("Show n more").
  await b.evaluate(`!${q(row)} && document.querySelector('#people .member-more')?.click()`);
  try { await waitFor(b, name + ' in the member list', `!!${q(row)}?.checkVisibility()`, 15000); }
  catch (e) { throw Error(e.message + ' ' + JSON.stringify(await b.evaluate(`({ row: !!${q(row)}, people: document.querySelector('#people')?.checkVisibility(), names: [...document.querySelectorAll('#people [data-ctl$=":row"]')].map((x) => x.textContent.trim().slice(0, 20) + (x.checkVisibility() ? '' : '(hidden)')), channel: document.querySelector('#channel-name')?.textContent, removed: !document.querySelector('#removed-screen').hidden })`))); }
  await contextMenu(b, row);
  await waitFor(b, name + '’s menu', `document.querySelector('#context-menu').matches(':popover-open') && document.querySelector('#context-menu').getAttribute('aria-label') === ${JSON.stringify(name)}`);
}
// Moderation entries for a member: their menu, then Moderate.
async function moderate(b, key) {
  await memberMenu(b, key);
  const name = { jamie: 'Jamie', theo: 'Theo', rik: 'Rik', sanne: 'Sanne', mara: 'Mara', jules: 'Jules' }[key];
  await submenu(b, 'moderate', '#context-menu', 'Moderate ' + name);
}
// The one entry toggles, so it must name what it will do before it is pressed.
async function serverMuteEntry(b, label) {
  await waitFor(b, 'menu offers ' + label, `document.querySelector('#context-menu [data-key=server-mute]')?.textContent.trim() === ${JSON.stringify(label)}`);
  await menuItem(b, 'server-mute');
}
const results = [];
const check = (name, ok, detail = '') => { results.push([name, ok]); console.log((ok ? 'ok   ' : 'FAIL ') + name + (ok ? '' : ' ' + detail)); };
async function step(name, fn) {
  try { const r = await fn(); check(name, r === true, typeof r === 'string' ? r : JSON.stringify(r)); }
  catch (e) { check(name, false, e.message); }
}

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary: arg('--binary'), log: () => {} });
const api = (who, cmd) => h.api(who, 'account', cmd);
const id = (key) => h.members[key].member_id;
const browsers = [];
const VIEWPORTS = { desktop: [1440, 900, false], compact: [820, 560, false], phone: [390, 844, true] };
async function viewport(b, name) {
  const [width, height, mobile] = VIEWPORTS[name];
  await b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, maxTouchPoints: 5 });
  await wait(250);
}
async function open(who, name = 'desktop') {
  const b = await launchBrowser({ label: 'mgmt-' + who, disableGpu: true });
  browsers.push(b);
  await b.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  await viewport(b, name);
  await b.navigate(h.signInUrl(who));
  await waitFor(b, who + ' signed in', "!document.querySelector('#panes').hidden && document.querySelectorAll('#channels .channel-section').length > 0", 30000);
  await waitFor(b, who + ' fonts', "document.fonts.status === 'loaded'");
  return b;
}
async function shot(b, name, view = 'desktop') {
  if (!shotDir) return;
  const [width, height] = VIEWPORTS[view];
  const { data } = await b.send('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width, height, scale: 1 } });
  await writeFile(shotDir + '/' + name + '-' + width + 'x' + height + '.png', Buffer.from(data, 'base64'));
}
// Screenshots of one surface at the three sizes: `show` opens it again after
// each resize, `hide` closes it.
async function shots(b, name, show, hide = async () => {}) {
  if (!shotDir) return;
  for (const view of ['desktop', 'compact', 'phone']) {
    await viewport(b, view);
    await show(view);
    await wait(300);
    await shot(b, name, view);
    await hide(view);
  }
  await viewport(b, 'desktop');
}
const openSettings = async (b, page) => {
  if (!(await b.evaluate(`${q('#settings-editor')}.open`))) {
    await click(b, '#open-settings');
    await waitFor(b, 'settings open', `${q('#settings-editor')}.open`);
  }
  const group = ['access','bans'].includes(page) && page;
  if (group) page = 'members';
  await click(b, `.settings-pages [data-page=${page}]`);
  if (group && !await b.evaluate(q('#people-' + group) + '.open')) await click(b, '#people-' + group + ' > summary');
  await waitFor(b, page + ' page', `!${q('[data-settings=' + page + ']')}.hidden`);
};
const closeSettings = async (b) => {
  if (!(await b.evaluate(`${q('#settings-editor')}.open`))) return;
  await click(b, '#settings-close');
  await waitFor(b, 'settings closed', `!${q('#settings-editor')}.open`);
};
const channelRow = (cid) => `#channels [data-id="${cid}"]`;
const hostChannels = async () => (await api('jamie', { op: 'list_channels' })).channels;

try {
  const J = await open('jamie');
  const T = await open('theo');

  if (before) {
    await shot(J, 'channels', 'desktop');
    await openSettings(J, 'access');
    await shots(J, 'roles', () => openSettings(J, 'access'));
    await closeSettings(J);
    await memberMenu(J, 'theo');
    await shots(J, 'member-menu', () => contextMenu(J, '#people [data-ctl="member:' + id('theo') + ':row"]'), () => closeMenus(J));
    await shots(T, 'theo-channels', async () => {});
    throw Object.assign(Error('before shots taken'), { done: true });
  }

  // ------------------------------------------------------------ what Theo sees
  await step('a member without manage permissions sees no management controls', async () => {
    const r = await T.evaluate("({ add: document.querySelectorAll('.sec-add').length, foot: !!document.querySelector('.channels-create-section'), drag: document.querySelectorAll('#channels [draggable=true]').length })");
    return (r.add === 0 && !r.foot && r.drag === 0) || r;
  });
  // With two or more sections Create section lives on their headings; the foot
  // button is checked at the end, with one section left (W217).
  const headingKeys = async (b) => {
    await closeMenus(b);
    await contextMenu(b, '#channels [data-section-id], #channels .sec-toggle');
    await wait(200);
    const keys = await b.evaluate("document.querySelector('#context-menu').matches(':popover-open') ? [...document.querySelectorAll('#context-menu [data-key]')].map((x) => x.dataset.key) : []");
    await closeMenus(b);
    return keys;
  };
  await step('the owner gets section +, Create section and draggable rows', async () => {
    const r = await J.evaluate("({ add: document.querySelectorAll('.sec-add').length, foot: !!document.querySelector('.channels-create-section'), sections: document.querySelectorAll('#channels [data-section-id]').length, drag: document.querySelectorAll('#channels [draggable=true]').length, label: document.querySelector('.sec-add')?.getAttribute('aria-label') })");
    const owner = await headingKeys(J), member = await headingKeys(T);
    return (r.add >= 2 && r.sections >= 2 && !r.foot && owner.includes('create-section') && !member.includes('create-section') && r.drag > 4 && /^Create channel in /.test(r.label)) || { r, owner, member };
  });
  await shot(J, 'channels');
  await step('Theo has no Roles or Bans groups; the owner has both', async () => {
    await openSettings(T, 'media');
    const t = await T.evaluate("['access', 'bans'].map((p) => document.querySelector('#people-' + p)?.checkVisibility() ?? false)");
    await closeSettings(T);
    await openSettings(J, 'access');
    const j = await J.evaluate("['access', 'bans'].map((p) => document.querySelector('#people-' + p)?.checkVisibility() ?? false)");
    return (!t[0] && !t[1] && j[0] && j[1]) || { t, j };
  });

  // ------------------------------------------------------------ roles
  await step('roles list in hierarchy order with @everyone last', async () => {
    await waitFor(J, 'role rail', "document.querySelectorAll('#role-rail .role-row').length >= 4");
    const names = await J.evaluate("[...document.querySelectorAll('#role-rail .role-row .role-name')].map((x) => x.textContent)");
    // The host puts a new role at position 1 (under Moderator and every
    // role before it); the demo seed keeps Regulars lowest.
    return (names.join('|') === 'Moderator|Mods|Regulars|@everyone') || names;
  });
  await shots(J, 'roles', () => openSettings(J, 'access'));
  await step('create a role, rename and recolour it', async () => {
    await setValue(J, '#role-create-name', 'Testers');
    await click(J, '#role-create-form button[type=submit]');
    await waitFor(J, 'Testers selected', "document.querySelector('#role-rail .role-row[aria-selected=true] .role-name')?.textContent === 'Testers'");
    await setValue(J, '#role-name-input', 'QA team');
    await J.evaluate("document.querySelector('#role-name-input').focus()");
    await press(J, 'Enter');
    await setValue(J, '[data-ctl="role:color"]', '#3498db');
    await until('renamed on host', async () => (await api('jamie', { op: 'list_roles' })).roles.some((r) => r.name === 'QA team' && /^#3498db$/i.test(r.color || '')));
    await waitFor(J, 'rail renamed', "[...document.querySelectorAll('#role-rail .role-name')].some((x) => x.textContent === 'QA team')");
    return true;
  });
  await step('Alt ↑ moves the selected role up the hierarchy (keyboard)', async () => {
    // A new role starts lowest: Moderator, Mods, Regulars, QA team.
    const qa = (await api('jamie', { op: 'list_roles' })).roles.find((r) => r.name === 'QA team');
    await J.evaluate(`document.querySelector('#role-rail .role-row[data-role-id="${qa.role_id}"]').focus()`);
    await press(J, 'ArrowUp', { modifiers: ALT });
    await until('QA team above Regulars', async () => {
      const roles = (await api('jamie', { op: 'list_roles' })).roles.filter((r) => !r.is_everyone).sort((a, b) => b.position - a.position).map((r) => r.name);
      return roles.join('|') === 'Moderator|Mods|QA team|Regulars';
    });
    const focused = await J.evaluate("document.activeElement?.dataset.roleId");
    return focused === String(qa.role_id) || 'focus left the role: ' + focused;
  });
  await step('dragging a role onto another reorders the hierarchy', async () => {
    const roles = (await api('jamie', { op: 'list_roles' })).roles;
    const qa = roles.find((r) => r.name === 'QA team');
    const regulars = roles.find((r) => r.name === 'Regulars');
    const hostOrder = roles.filter((r) => !r.is_everyone).sort((a, b) => b.position - a.position).map((r) => r.name).join('|');
    await waitFor(J, 'rail in host order', `[...document.querySelectorAll('#role-rail .role-name')].slice(0, -1).map((x) => x.textContent).join('|') === ${JSON.stringify(hostOrder)}`);
    await wait(500);
    await drag(J, `#role-rail .role-row[data-role-id="${qa.role_id}"]`, `#role-rail .role-row[data-role-id="${regulars.role_id}"]`, true);
    await until('QA team lowest', async () => {
      const order = (await api('jamie', { op: 'list_roles' })).roles.filter((r) => !r.is_everyone).sort((a, b) => b.position - a.position).map((r) => r.name);
      return order.at(-1) === 'QA team';
    });
    const rail = await J.evaluate("[...document.querySelectorAll('#role-rail .role-name')].map((x) => x.textContent)");
    return rail.at(-2) === 'QA team' || rail;
  });
  await step('permission switches save; members are added from the role', async () => {
    await click(J, '[data-ctl="perm:manage_messages"]');
    await until('perm saved', async () => (await api('jamie', { op: 'list_roles' })).roles.find((r) => r.name === 'QA team').permissions.includes('manage_messages'));
    await setValue(J, '[data-ctl="role:add-member"]', String(id('theo')));
    await click(J, '[data-ctl="role:add"]');
    await until('Theo holds it', async () => (await api('jamie', { op: 'list_roles' })).roles.find((r) => r.name === 'QA team').member_ids.includes(id('theo')));
    await waitFor(J, 'chip', `!!${q('[data-ctl="role:remove:' + id('theo') + '"]')}`);
    return true;
  });
  await step('renaming an uncoloured role keeps it uncoloured', async () => {
    const qa = (await api('jamie', { op: 'list_roles' })).roles.find((r) => r.name === 'QA team');
    await J.evaluate(`document.querySelector('#role-rail .role-row[data-role-id="${qa.role_id}"]').click()`);
    await waitFor(J, 'QA selected', `${q('#role-rail .role-row[aria-selected=true]')}?.dataset.roleId === '${qa.role_id}'`);
    await click(J, '.role-swatch.is-none');
    await until('colour cleared on host', async () => (await api('jamie', { op: 'list_roles' })).roles.find((r) => r.role_id === qa.role_id).color === null);
    // Drawn again from the host's answer: No colour pressed, the picker cleared.
    await until('uncoloured in the editor', async () => J.evaluate("document.querySelector('.role-swatch.is-none')?.getAttribute('aria-pressed') === 'true' && document.querySelector('[data-ctl=\"role:color\"]')?.dataset.cleared === '1'"));
    await wait(300);
    await J.evaluate("document.querySelector('#role-name-input').focus()");
    await setValue(J, '#role-name-input', 'QA crew');
    await press(J, 'Tab');
    await until('renamed', async () => (await api('jamie', { op: 'list_roles' })).roles.some((r) => r.name === 'QA crew'));
    const r = (await api('jamie', { op: 'list_roles' })).roles.find((x) => x.name === 'QA crew');
    await waitFor(J, 'rail renamed', "[...document.querySelectorAll('#role-rail .role-name')].some((x) => x.textContent === 'QA crew')");
    await wait(300);
    await J.evaluate("document.querySelector('#role-name-input').focus()");
    await setValue(J, '#role-name-input', 'QA team');
    await press(J, 'Enter');
    await until('named back', async () => (await api('jamie', { op: 'list_roles' })).roles.some((x) => x.name === 'QA team' && x.color === null));
    await waitFor(J, 'rail named back', "[...document.querySelectorAll('#role-rail .role-name')].some((x) => x.textContent === 'QA team')");
    return r.color === null || r;
  });
  await step('a refused name survives a permission refresh and can be retried', async () => {
    await J.evaluate("document.querySelector('#role-name-input').focus()");
    await setValue(J, '#role-name-input', 'Moderator');
    await press(J, 'Enter');
    await waitFor(J, 'name refused', "!!document.querySelector('.role-detail [data-error=name]')");
    await click(J, '[data-perm="create_invites"]');
    await waitFor(J, 'permission saved', "!document.querySelector('.role-state').textContent.includes('Saving')");
    const retained = await J.evaluate("document.querySelector('#role-name-input').value === 'Moderator' && !!document.querySelector('.role-detail [data-error=name]')");
    await J.evaluate("document.querySelector('#role-name-input').focus()");
    await setValue(J, '#role-name-input', 'QA team');
    await press(J, 'Enter');
    return retained && await J.evaluate("!document.querySelector('.role-detail [data-error=name]')");
  });
  async function cancelGrant(perm) {
    const sw = '[data-perm="' + perm + '"]';
    await click(J, sw);
    await waitFor(J, 'confirmation with Cancel focused', "document.activeElement.dataset.action === 'cancel'");
    await press(J, 'Enter');
    await waitFor(J, 'grant cancelled', "!document.querySelector('#mgmt-dialog').open");
    return J.evaluate('!' + q(sw) + '.checked');
  }
  await step('Administrator needs confirmation, Enter cancels', () => cancelGrant('administrator'));
  await step('@everyone is editable but has no Delete', async () => {
    await click(J, '#role-rail .role-row:last-child');
    await waitFor(J, 'everyone selected', "document.querySelector('#role-rail .role-row[aria-selected=true] .role-name')?.textContent === '@everyone'");
    const r = await J.evaluate("({ del: !!document.querySelector('[data-ctl=\"role:delete\"]:not(:disabled)'), sw: document.querySelectorAll('.roles-editor input.sw:not(:disabled)').length })");
    return (!r.del && r.sw > 5) || r;
  });
  await step('moderation for @everyone needs confirmation', () => cancelGrant('kick_members'));
  await step('Send messages off for @everyone disables Theo\'s composer live, with the reason', async () => {
    await J.evaluate("document.querySelector('[data-ctl=\"perm:send_messages\"]').click()");
    await waitFor(T, 'composer blocked', "document.querySelector('#message').disabled && document.querySelector('#compose-form').dataset.blocked === 'true'", 15000);
    const ph = await T.evaluate("document.querySelector('#message').placeholder");
    return /can.t send messages/i.test(ph) || ph;
  });
  await shot(T, 'composer-blocked');
  await step('Send messages back on: Theo\'s composer comes back', async () => {
    await J.evaluate("document.querySelector('[data-ctl=\"perm:send_messages\"]').click()");
    await waitFor(T, 'composer open', "!document.querySelector('#message').disabled", 15000);
    return true;
  });
  await step('delete the role (confirm)', async () => {
    const qa = (await api('jamie', { op: 'list_roles' })).roles.find((r) => r.name === 'QA team');
    await click(J, `#role-rail .role-row[data-role-id="${qa.role_id}"]`);
    await waitFor(J, 'QA selected', `${q('#role-rail .role-row[aria-selected=true]')}?.dataset.roleId === '${qa.role_id}'`);
    await click(J, '[data-ctl="role:delete"]');
    await waitFor(J, 'safe focus', "document.activeElement.dataset.action === 'cancel'");
    await press(J, 'Enter');
    await waitFor(J, 'deletion cancelled', "!document.querySelector('#mgmt-dialog').open");
    await click(J, '[data-ctl="role:delete"]');
    await press(J, 'Tab');
    await waitFor(J, 'explicit delete', "document.activeElement.dataset.action === 'delete-role'");
    await press(J, 'Enter');
    await until('role gone', async () => !(await api('jamie', { op: 'list_roles' })).roles.some((r) => r.name === 'QA team'));
    return true;
  });
  await closeSettings(J);

  // ------------------------------------------------------------ a moderator with Manage roles
  const roleOrder = async () => (await api('jamie', { op: 'list_roles' })).roles.filter((r) => !r.is_everyone).sort((a, b) => b.position - a.position).map((r) => r.name).join('|');
  const modRole = (await api('jamie', { op: 'list_roles' })).roles.find((r) => r.builtin === 'moderator');
  await api('jamie', { op: 'set_role_permissions', role_id: modRole.role_id, permissions: [...modRole.permissions, 'manage_roles'] });
  const JU = await open('jules');
  await step('a moderator with Manage roles reorders the roles below them (Move up)', async () => {
    await openSettings(JU, 'access');
    const regulars = (await api('jamie', { op: 'list_roles' })).roles.find((r) => r.name === 'Regulars');
    await waitFor(JU, 'role rail', `!!${q('#role-rail .role-row[data-role-id="' + regulars.role_id + '"]')}`);
    // Their own highest role (Moderator) can't move, with the reason.
    await click(JU, `#role-rail .role-row[data-role-id="${modRole.role_id}"]`);
    await waitFor(JU, 'Moderator selected', `${q('#role-rail .role-row[aria-selected=true]')}?.dataset.roleId === '${modRole.role_id}'`);
    const own = await JU.evaluate("({ up: document.querySelector('[data-ctl=\"role:up\"]').disabled, down: document.querySelector('[data-ctl=\"role:down\"]').disabled, draggable: document.querySelector('#role-rail .role-row[aria-selected=true]').draggable })");
    await click(JU, `#role-rail .role-row[data-role-id="${regulars.role_id}"]`);
    await waitFor(JU, 'Regulars selected', `${q('#role-rail .role-row[aria-selected=true]')}?.dataset.roleId === '${regulars.role_id}'`);
    const mods = (await api('jamie', { op: 'list_roles' })).roles.find((r) => r.name === 'Mods');
    const upReason = await JU.evaluate("document.querySelector('[data-ctl=\"role:up\"]').disabled ? document.querySelector('[data-ctl=\"role:up\"]').title : ''");
    await click(JU, '[data-ctl="role:up"]');
    try { await until('Regulars above Mods', async () => (await roleOrder()) === 'Moderator|Regulars|Mods', 8000); }
    catch { return { own, upReason, order: await roleOrder(), error: await JU.evaluate("document.querySelector('.roles-error')?.textContent") }; }
    // And back, by drag: Mods onto Regulars' upper half.
    await waitFor(JU, 'rail redrawn', `[...document.querySelectorAll('#role-rail .role-name')].map((x) => x.textContent).join('|') === 'Moderator|Regulars|Mods|@everyone'`);
    await drag(JU, `#role-rail .role-row[data-role-id="${mods.role_id}"]`, `#role-rail .role-row[data-role-id="${regulars.role_id}"]`);
    try { await until('Mods back above Regulars', async () => (await roleOrder()) === 'Moderator|Mods|Regulars', 8000); }
    catch { return { drag: await roleOrder(), error: await JU.evaluate("document.querySelector('.roles-error')?.textContent") }; }
    const err = await JU.evaluate("document.querySelector('.roles-error')?.hidden !== false");
    return (own.up && own.down && !own.draggable && err) || { own, err };
  });
  await closeSettings(JU);
  await api('jamie', { op: 'set_role_permissions', role_id: modRole.role_id, permissions: modRole.permissions });

  // ------------------------------------------------------------ private channel
  const lfg = h.channels.lfg;
  const lounge = h.channels.lounge;
  await step('Permissions on #lfg: Private channel hides it from Theo live', async () => {
    await openChannelPermissions(J, channelRow(lfg));
    await shots(J, 'channel-permissions', async () => {
      if (!(await dialogOpen(J))) await openChannelPermissions(J, channelRow(lfg));
    });
    await J.evaluate("document.querySelector('[data-ctl=\"ovr:private\"]').click()");
    await waitFor(T, '#lfg gone for Theo', `!${q(channelRow(lfg))}`, 15000);
    return true;
  });
  await step('an allow override for Theo brings #lfg back for Theo only', async () => {
    await setValue(J, '[data-ctl="ovr:target"]', 'member:' + id('theo'));
    await waitFor(J, 'member rows', "!!document.querySelector('[data-ctl=\"ovr:view_channels:allow\"]')");
    await J.evaluate("document.querySelector('[data-ctl=\"ovr:view_channels:allow\"]').click()");
    await waitFor(T, '#lfg back for Theo', `!!${q(channelRow(lfg))}`, 15000);
    const ovr = await api('jamie', { op: 'get_channel_overrides', channel_id: lfg });
    const list = ovr.overrides ?? ovr;
    return JSON.stringify(list).includes('view_channels') || ovr;
  });
  await step('clearing and making it public again', async () => {
    await J.evaluate("document.querySelector('[data-ctl=\"ovr:clear\"]')?.click()");
    await wait(300);
    await J.evaluate("document.querySelector('[data-ctl=\"ovr:private\"]').click()");
    await until('public on host', async () => !(await hostChannels()).find((c) => c.channel_id === lfg)?.private);
    await J.evaluate("document.querySelector('#mgmt-dialog').close()");
    return true;
  });

  // ------------------------------------------------------------ channels and sections
  let events = null;
  await step('Create section from a section heading’s menu', async () => {
    await contextMenu(J, '#channels [data-section-id]');
    await menuItem(J, 'create-section');
    await waitFor(J, 'section dialog', "!!document.querySelector('#mgmt-dialog[open] input')");
    await setValue(J, '#mgmt-dialog[open] input', 'Events');
    await dialogAction(J, 'create-section');
    await until('section on host', async () => { const r = await api('jamie', { op: 'list_channels' }); events = (r.sections || []).find((s) => s.name === 'Events'); return events; });
    await waitFor(J, 'section shown', `!!${q('#channels [data-section-id="' + events.section_id + '"]')}`);
    return true;
  });
  let night = null;
  await step('section + creates a channel in it (private option there)', async () => {
    await click(J, `[data-ctl="sec-add:${events.section_id}"]`);
    await waitFor(J, 'channel dialog', "!!document.querySelector('#mgmt-dialog[open] input')");
    const has = await J.evaluate("({ kinds: document.querySelectorAll('#mgmt-dialog[open] input[type=radio]').length, priv: !!document.querySelector('#mgmt-dialog[open] input.sw') })");
    await setValue(J, '#mgmt-dialog[open] input:not([type=radio]):not([type=checkbox])', 'game-night');
    await dialogAction(J, 'create-channel');
    await until('channel on host', async () => { night = (await hostChannels()).find((c) => c.name === 'game-night'); return night; });
    await waitFor(J, 'row shown', `!!${q(channelRow(night.channel_id))}`);
    await waitFor(T, 'Theo sees it, in Events', `!!${q(channelRow(night.channel_id))} && [...document.querySelectorAll('#channels .channel-section')].some((s) => s.textContent.includes('Events') && s.querySelector('[data-id="${night.channel_id}"]'))`, 15000);
    return (night.section_id === events.section_id && has.kinds >= 2 && has.priv) || { night, has };
  });
  await step('channel menu: Rename', async () => {
    await contextMenu(J, channelRow(night.channel_id));
    const keys = await menuKeys(J, '#notify-menu');
    for (const k of ['edit', 'move', 'delete']) if (!keys.includes(k)) return { keys };
    await shots(J, 'channel-menu', async () => { if (!(await J.evaluate("document.querySelector('#notify-menu').matches(':popover-open')"))) await contextMenu(J, channelRow(night.channel_id)); });
    await submenu(J, 'move', '#notify-menu', 'Move game-night');
    const moves = await menuKeys(J);
    for (const k of ['move-section', 'move-up', 'move-down']) if (!moves.some((x) => x.startsWith(k))) return { moves };
    await closeMenus(J);
    await contextMenu(J, channelRow(night.channel_id));
    await menuItem(J, 'edit', '#notify-menu');
    await waitFor(J, 'edit dialog', "!!document.querySelector('#mgmt-dialog[open] input')");
    const form = await J.evaluate("(() => { const d = document.querySelector('#mgmt-dialog[open]'); return { topic: !!d.querySelector('textarea'), icon: !!d.querySelector('input[type=file]') && /Choose image/.test(d.textContent), perms: !!d.querySelector('button[data-action=permissions]') }; })()");
    if (!form.topic || !form.icon || !form.perms) return { form };
    await setValue(J, '#mgmt-dialog[open] input:not([type=file])', 'game-nights');
    // An unsaved name is not dropped by leaving for the permissions.
    await dialogAction(J, 'permissions', { stays: true });
    await waitFor(J, 'save first', "/Save your changes before editing permissions/.test(document.querySelector('#mgmt-dialog[open] #mgmt-error')?.textContent || '')");
    await dialogAction(J, 'save-channel');
    await until('renamed', async () => (await hostChannels()).some((c) => c.name === 'game-nights'));
    await waitFor(T, 'Theo sees the new name', `${q(channelRow(night.channel_id))}?.textContent.includes('game-nights')`, 15000);
    return true;
  });
  // A move commits before the channel-list refresh has replaced the old
  // row. The old row still has its former section's menu and drag handlers.
  const eventsOrder = () => hostChannels().then(channels => channels.filter(c => c.section_id === events.section_id)
    .sort((a,b) => a.position - b.position).map(c => c.channel_id));
  const eventsDrawn = order => waitFor(J, 'Events rows in host order ' + order, `(() => {
    const section = document.querySelector('#channels [data-section-id="${events.section_id}"]')?.closest('.channel-section');
    return !!section && [...section.querySelectorAll('button[data-id]')].map(b => b.dataset.id).join() === '${order.join()}';
  })()`);
  await step('channel menu: Move to section moves #lfg into Events', async () => {
    await contextMenu(J, channelRow(lfg));
    await submenu(J, 'move', '#notify-menu', 'Move lfg');
    await submenu(J, 'move-section', '#context-menu', 'Move lfg to');
    const accessNote = await J.evaluate("document.querySelector('#context-menu [data-key=move-access-note]')?.textContent ?? null");
    if (!/Existing channel access is kept/.test(accessNote || '')) return { accessNote };
    await menuItem(J, 'section:' + events.section_id);
    try { await until('moved', async () => (await hostChannels()).find((c) => c.channel_id === lfg).section_id === events.section_id, 8000); }
    catch (e) { return { status: await J.evaluate("document.querySelector('#channel-description').textContent"), menu: await menuKeys(J), c: (await hostChannels()).find((c) => c.channel_id === lfg) }; }
    await eventsDrawn([night.channel_id, lfg]);
    const statusText = await J.evaluate("document.querySelector('#channel-description').textContent");
    if (!/moved to .*Existing channel access was kept\./.test(statusText)) return { statusText };
    return true;
  });
  await step('keyboard reorder: Move up', async () => {
    const order0 = await eventsOrder();
    const last = order0.at(-1);
    await contextMenu(J, channelRow(last));
    await menuItem(J, 'move', '#notify-menu');
    await menuItem(J, 'move-up');
    await until('order changed', async () => {
      const order = await eventsOrder();
      return order.indexOf(last) === order0.length - 2;
    });
    return true;
  });
  await step('drag a channel onto another reorders within the section', async () => {
    const order0 = await eventsOrder();
    await eventsDrawn(order0);
    await drag(J, channelRow(order0[0]), channelRow(order0[1]), true);
    await until('dragged', async () => {
      const order = await eventsOrder();
      return order[0] === order0[1] && order[1] === order0[0];
    });
    return true;
  });
  await step('drag a channel onto another section moves it across', async () => {
    const clips = h.channels.clips;
    await eventsDrawn(await eventsOrder());
    await drag(J, channelRow(clips), channelRow(night.channel_id), false);
    await until('clips in Events', async () => (await hostChannels()).find((c) => c.channel_id === clips).section_id === events.section_id);
    return true;
  });
  await step('drag a section heading reorders sections', async () => {
    const before = (await api('jamie', { op: 'list_channels' })).sections.sort((a, b) => a.position - b.position).map((s) => s.section_id);
    await drag(J, `#channels [data-section-id="${events.section_id}"]`, `#channels [data-section-id="${before[0]}"]`);
    await until('Events first', async () => (await api('jamie', { op: 'list_channels' })).sections.sort((a, b) => a.position - b.position)[0].section_id === events.section_id);
    await waitFor(J, 'Events drawn first', `document.querySelector('#channels [data-section-id]')?.dataset.sectionId === '${events.section_id}'`);
    await waitFor(T, 'Events first for Theo too', "document.querySelector('#channels .channel-section')?.textContent.includes('Events')", 15000);
    return true;
  });
  await step('section menu: Move down puts it back (keyboard alternative)', async () => {
    await contextMenu(J, `#channels [data-section-id="${events.section_id}"]`);
    await submenu(J, 'move', '#context-menu', 'Move Events');
    const keys = await menuKeys(J);
    await menuItem(J, 'section-down');
    try { await until('Events second', async () => (await api('jamie', { op: 'list_channels' })).sections.sort((a, b) => a.position - b.position)[1].section_id === events.section_id, 8000); }
    catch { return { keys, status: await J.evaluate("document.querySelector('#channel-description').textContent"), host: (await api('jamie', { op: 'list_channels' })).sections }; }
    return true;
  });
  await step('a section dropped on the lower half of the last one goes last', async () => {
    const order0 = (await api('jamie', { op: 'list_channels' })).sections.sort((a, b) => a.position - b.position).map((s) => s.section_id);
    const last = order0.at(-1);
    if (last === events.section_id) return order0;
    await drag(J, `#channels [data-section-id="${events.section_id}"]`, `#channels [data-section-id="${last}"]`, true);
    await until('Events last', async () => (await api('jamie', { op: 'list_channels' })).sections.sort((a, b) => a.position - b.position).at(-1).section_id === events.section_id, 8000);
    return true;
  });
  await step('two-step channel delete shows the message count', async () => {
    await h.api('jamie', 'history', { op: 'send_message', channel_id: night.channel_id, client_message_id: 'mgmt-1', body: 'first plan' });
    await contextMenu(J, channelRow(night.channel_id));
    await menuItem(J, 'delete', '#notify-menu');
    await waitFor(J, 'delete dialog with counts', "/has 1 message/.test(document.querySelector('#mgmt-dialog[open]')?.textContent || '')");
    await shots(J, 'channel-delete', async () => {
      if (!(await dialogOpen(J))) { await contextMenu(J, channelRow(night.channel_id)); await menuItem(J, 'delete', '#notify-menu'); await waitFor(J, 'delete dialog', "/has 1 message/.test(document.querySelector('#mgmt-dialog[open]')?.textContent || '')"); }
    });
    await dialogAction(J, 'delete-channel');
    await until('deleted', async () => !(await hostChannels()).some((c) => c.channel_id === night.channel_id));
    await waitFor(T, 'gone for Theo', `!${q(channelRow(night.channel_id))}`, 15000);
    return true;
  });
  await step('Delete section moves its channels to no section', async () => {
    await contextMenu(J, `#channels [data-section-id="${events.section_id}"]`);
    await menuItem(J, 'delete-section');
    await dialogAction(J, 'delete-section');
    await until('section gone', async () => !(await api('jamie', { op: 'list_channels' })).sections.some((s) => s.section_id === events.section_id));
    const c = (await hostChannels()).find((x) => x.channel_id === lfg);
    return (c && c.section_id == null) || c;
  });

  // ------------------------------------------------------------ a member with only Manage channels
  // Theo: Regulars and Builders (Manage channels, below Regulars). The
  // Voice channels section holds Mods only, which he can't see.
  const builders = await api('jamie', { op: 'create_role', name: 'Builders', permissions: ['manage_channels'] });
  await api('jamie', { op: 'assign_role', role_id: builders.role_id, member_id: id('theo') });
  await step('manage_channels only: Permissions opens in a section with a channel they can’t see', async () => {
    await waitFor(T, 'Theo gets the management controls', "document.querySelectorAll('.sec-add').length > 0", 15000);
    try { await openChannelPermissions(T, channelRow(lounge)); }
    catch (e) { return { error: e.message, status: await T.evaluate("document.querySelector('#channel-description').textContent") }; }
    const r = await T.evaluate(`(() => {
      const d = document.querySelector('#mgmt-dialog[open]');
      const st = (sel) => { const b = d.querySelector(sel); return b ? (b.disabled ? 'off:' + b.title : 'on') : 'missing'; };
      return { lead: d.querySelector('.mgmt-lead')?.textContent || '', viewAllow: st('[data-ctl="ovr:view_channels:allow"]'), msgAllow: st('[data-ctl="ovr:manage_messages:allow"]'), msgDeny: st('[data-ctl="ovr:manage_messages:deny"]') };
    })()`);
    // A role above Theo: every control disabled, saying why.
    await setValue(T, '[data-ctl="ovr:target"]', 'role:' + modRole.role_id);
    const high = await T.evaluate("(() => { const b = document.querySelector('#mgmt-dialog[open] [data-ctl=\"ovr:speak:deny\"]'); return b.disabled ? b.title : 'enabled'; })()");
    await T.evaluate("document.querySelector('#mgmt-dialog').close()");
    const ok = /Section overrides are hidden because you can.t see every channel in it/.test(r.lead) && r.viewAllow === 'on' && r.msgDeny === 'on' && /^off:You can only allow manage messages/.test(r.msgAllow) && /roles below your highest role/.test(high);
    return ok || { r, high };
  });
  let secret = null;
  await step('manage_channels only: a private channel keeps its creator and the role picked', async () => {
    const textSection = (await api('jamie', { op: 'list_channels' })).sections.find((s) => s.name === 'Text channels');
    await click(T, `[data-ctl="sec-add:${textSection.section_id}"]`);
    await waitFor(T, 'channel dialog', "!!document.querySelector('#mgmt-dialog[open] input.sw')");
    await setValue(T, '#mgmt-dialog[open] input:not([type=radio]):not([type=checkbox])', 'secret-room');
    await T.evaluate("(() => { const sw = document.querySelector('#mgmt-dialog[open] input.sw'); sw.click(); })()");
    await waitFor(T, 'role list', `!!${q('#mgmt-dialog[open] input[data-role-id="' + builders.role_id + '"]')}`);
    const regulars = (await api('jamie', { op: 'list_roles' })).roles.find((r) => r.name === 'Regulars');
    const regBlocked = await T.evaluate(`document.querySelector('#mgmt-dialog[open] input[data-role-id="${regulars.role_id}"]').disabled`);
    await T.evaluate(`document.querySelector('#mgmt-dialog[open] input[data-role-id="${builders.role_id}"]').click()`);
    await dialogAction(T, 'create-channel');
    await until('channel on host', async () => { secret = (await hostChannels()).find((c) => c.name === 'secret-room'); return secret; });
    await waitFor(T, 'Theo still sees it', `!!${q(channelRow(secret.channel_id))}`, 15000);
    const ovr = (await api('jamie', { op: 'get_channel_overrides', channel_id: secret.channel_id })).overrides;
    const has = (type, tid, list, perm) => ovr.some((o) => o.target_type === type && o.target_id === tid && o[list].includes(perm));
    const status = await T.evaluate("document.querySelector('#channel-description').textContent");
    const ok = regBlocked && secret.private && has('role', builders.role_id, 'allow', 'view_channels') && has('member', id('theo'), 'allow', 'view_channels') && ovr.some((o) => o.target_type === 'role' && o.deny.includes('view_channels'));
    return ok || { regBlocked, secret, ovr, status };
  });
  if (secret) await api('jamie', { op: 'delete_channel', channel_id: secret.channel_id }).then((r) => api('jamie', { op: 'delete_channel', channel_id: secret.channel_id, confirm_token: r.confirm_token })).catch(() => {});
  await api('jamie', { op: 'delete_role', role_id: builders.role_id });
  await waitFor(T, 'Theo’s management controls go', "document.querySelectorAll('.sec-add').length === 0", 15000);

  // ------------------------------------------------------------ moderation, invites
  await step('member menu lists moderation entries for the owner, none for Theo', async () => {
    await memberMenu(J, 'rik');
    const top = await menuKeys(J);
    // (The member list is a drawer below 1440: this menu's shot is the wide one.)
    await shot(J, 'member-menu');
    await submenu(J, 'moderate', '#context-menu', 'Moderate Rik');
    const j = await menuKeys(J);
    await closeMenus(J);
    await memberMenu(T, 'rik');
    const t = await menuKeys(T);
    await closeMenus(T);
    return (top.includes('moderate') && ['roles', 'kick', 'ban'].every((k) => j.includes(k)) && !t.some((k) => /^(moderate|kick|ban|roles|server-mute|disconnect)/.test(k))) || { top, j, t };
  });
  await step('voice invite: picker, card on Theo, Dismiss tells Jamie', async () => {
    await J.evaluate(`document.querySelector('${channelRow(lounge)}').click()`);
    await waitFor(J, 'lounge selected', "!!document.querySelector('#voice-invite')?.checkVisibility()");
    const openPicker = async () => {
      await click(J, '#voice-invite');
      const keys = await (async () => { await waitFor(J, 'invite menu', "!!document.querySelector('#context-menu [data-key=invite-members]')"); return menuKeys(J); })();
      await menuItem(J, 'invite-members');
      await waitFor(J, 'picker', "!!document.querySelector('#mgmt-dialog[open].vinvite-dialog')");
      return keys;
    };
    const keys = await openPicker();
    if (keys[0] !== 'invite-members' || keys[1] !== 'invite-link') return keys;
    await shots(J, 'voice-invite-picker', async () => { if (!(await dialogOpen(J))) await openPicker(); });
    await setValue(J, '[data-ctl="vinvite:search"]', 'the');
    await waitFor(J, 'Theo listed', `!!${q('#mgmt-dialog[open] input[type=checkbox][value="' + id('theo') + '"]')}`);
    await J.evaluate(`document.querySelector('#mgmt-dialog[open] input[type=checkbox][value="${id('theo')}"]').click()`);
    await dialogAction(J, 'send-invite');
    await waitFor(T, 'invite card', "!!document.querySelector('.voice-invite-card')", 15000);
    const text = await T.evaluate("document.querySelector('.voice-invite-card').textContent");
    await shots(T, 'voice-invite-card', async () => {});
    await click(T, '.voice-invite-card [data-action=vi-dismiss]');
    await waitFor(J, 'declined status', "/Theo dismissed your invite to Lounge/.test(document.body.textContent)", 15000);
    return /Jamie invites you to Lounge/.test(text) || text;
  });
  await step('a second invite at once is refused politely, inline (HTTP 429 read)', async () => {
    await click(J, '#voice-invite');
    await menuItem(J, 'invite-members');
    await waitFor(J, 'Theo listed', `!!${q('#mgmt-dialog[open] input[type=checkbox][value="' + id('theo') + '"]')}`);
    await J.evaluate(`document.querySelector('#mgmt-dialog[open] input[type=checkbox][value="${id('theo')}"]').click()`);
    await dialogAction(J, 'send-invite', { stays: true });
    await waitFor(J, 'inline error', "!document.querySelector('#mgmt-error').hidden");
    const t = await J.evaluate("document.querySelector('#mgmt-error').textContent");
    await J.evaluate("document.querySelector('#mgmt-dialog').close()");
    return /Too many invites just now\. Try again in \d+ seconds?\./.test(t) || t;
  });
  await step('voice invite Join puts Theo in the channel', async () => {
    await until('invite accepted by host', async () => {
      try { await api('jamie', { op: 'invite_to_voice', channel_id: lounge, member_ids: [id('theo')] }); return true; } catch { await wait(1000); return false; }
    }, 40000);
    await waitFor(T, 'invite card', "!!document.querySelector('.voice-invite-card [data-action=vi-join]')", 15000);
    await click(T, '.voice-invite-card [data-action=vi-join]');
    // W238: a fresh device asks once on the small first-time card.
    const confirm = '.join-prompt [data-action=confirm-voice]';
    await waitFor(T, 'Join with mic confirmation', `${q(confirm)}?.checkVisibility() && ${q(confirm)}.textContent.includes('Join with mic')`);
    await click(T, confirm);
    await waitFor(T, 'in voice', "!!document.querySelector('#voice-dock')?.checkVisibility() && document.querySelector('#voice-dock').textContent.includes('Voice connected')", 20000);
    return true;
  });
  await step('server mute: Theo sees "Muted by a moderator", Jamie sees the mark', async () => {
    await moderate(J, 'theo');
    await serverMuteEntry(J, 'Server mute');
    await waitFor(T, 'self server-muted', "document.querySelector('#me-mute')?.classList.contains('is-server-muted')", 15000);
    const t = await T.evaluate("({ disabled: document.querySelector('#me-mute').disabled || document.querySelector('#me-mute').getAttribute('aria-disabled') === 'true', label: document.querySelector('#me-mute').getAttribute('aria-label') || document.querySelector('#me-mute').title })");
    await waitFor(J, 'mark for others', `!!${q('#channels [data-member-id="' + id('theo') + '"][data-server-muted]')}`, 15000);
    await shot(T, 'server-muted-self');
    await shot(J, 'server-muted-others');
    return (t.disabled && /moderator/i.test(t.label)) || t;
  });
  await step('server unmute', async () => {
    await moderate(J, 'theo');
    await serverMuteEntry(J, 'Server unmute');
    await waitFor(T, 'unmuted', "!document.querySelector('#me-mute')?.classList.contains('is-server-muted')", 15000);
    return true;
  });
  await step('Disconnect takes Theo out of voice', async () => {
    await moderate(J, 'theo');
    await menuItem(J, 'disconnect');
    await waitFor(T, 'out of voice', "!document.querySelector('#voice-dock')?.checkVisibility() || !document.querySelector('#voice-dock').textContent.includes('Voice connected')", 15000);
    return true;
  });

  const R = await open('rik');
  // Rik's saved server shortcuts: this server and another.
  await R.evaluate("localStorage.setItem('noise.serverShortcuts.v1', JSON.stringify([location.origin, 'https://other.example'])); window.__removedEvents = 0; addEventListener('noise:server-removed', () => window.__removedEvents++); void 0");
  await step('Kick (confirm): Rik sees the removal screen', async () => {
    await moderate(J, 'rik');
    await menuItem(J, 'kick');
    await waitFor(J, 'Kick starts on Cancel', "document.activeElement.dataset.action === 'cancel'");
    await J.evaluate("document.querySelector('#mgmt-dialog textarea').focus()");
    await press(J, 'Enter');
    await waitFor(J, 'Enter inserts a newline in the reason', "document.querySelector('#mgmt-dialog[open] textarea')?.value === '\\n'");
    await shots(J, 'kick-confirm', async () => {
      if (!(await dialogOpen(J))) { await moderate(J, 'rik'); await menuItem(J, 'kick'); }
    });
    await dialogAction(J, 'kick');
    try { await waitFor(R, 'removed screen', "!document.querySelector('#removed-screen').hidden", 15000); }
    catch { return { dialog: await J.evaluate("document.querySelector('#mgmt-dialog')?.open + ' ' + document.querySelector('#mgmt-error')?.textContent"), status: await J.evaluate("document.querySelector('#channel-description').textContent"), rik: await R.evaluate("({ login: document.querySelector('#login').hidden, entry: document.querySelector('#entry').hidden, panes: document.querySelector('#panes').hidden, removed: document.querySelector('#removed-screen').hidden, ls: document.querySelector('#login-status').textContent })"), members: (await api('jamie', { op: 'list_members' })).members.map((m) => m.display_name) }; }
    const t = await R.evaluate("document.querySelector('#removed-screen').textContent");
    await shots(R, 'kicked', async () => {});
    return /removed|kicked/i.test(t) || t;
  });
  await step('kicked: the server leaves Rik’s saved shortcuts (others stay)', async () => {
    const r = await R.evaluate("({ events: window.__removedEvents, saved: JSON.parse(localStorage.getItem('noise.serverShortcuts.v1') || 'null'), origin: location.origin })");
    return (r.events >= 1 && Array.isArray(r.saved) && !r.saved.some((x) => x.startsWith(r.origin)) && r.saved.includes('https://other.example')) || r;
  });
  const S = await open('sanne');
  await step('Ban with a reason: Sanne sees it, Bans lists it, Unban', async () => {
    await moderate(J, 'sanne');
    await menuItem(J, 'ban');
    await waitFor(J, 'ban dialog', "!!document.querySelector('#mgmt-dialog[open] textarea, #mgmt-dialog[open] input')");
    await setValue(J, '#mgmt-dialog[open] textarea, #mgmt-dialog[open] input', 'Spamming links');
    await dialogAction(J, 'ban');
    await waitFor(S, 'banned screen', "!document.querySelector('#removed-screen').hidden && document.querySelector('#removed-screen').textContent.includes('Spamming links')", 15000);
    await shots(S, 'banned', async () => {});
    await openSettings(J, 'bans');
    await waitFor(J, 'ban row', `!!${q('[data-ctl="ban:unban:' + id('sanne') + '"]')}`);
    const row = await J.evaluate("document.querySelector('#bans-editor').textContent");
    await shots(J, 'bans', () => openSettings(J, 'bans'));
    await click(J, `[data-ctl="ban:unban:${id('sanne')}"]`);
    await until('unbanned', async () => !(await api('jamie', { op: 'list_bans' })).bans.length);
    await closeSettings(J);
    return (/Spamming links/.test(row) && /Jamie/.test(row)) || row;
  });

  await step('with one section left, Create section stays at the foot of the list', async () => {
    const sections = (await api('jamie', { op: 'list_channels' })).sections.sort((a, b) => a.position - b.position);
    for (const s of sections.slice(1)) await api('jamie', { op: 'delete_section', section_id: s.section_id });
    await waitFor(J, 'foot button', "document.querySelectorAll('#channels [data-section-id]').length === 1 && !!document.querySelector('.channels-create-section')?.checkVisibility()", 30000);
    const member = await T.evaluate("!!document.querySelector('.channels-create-section')");
    await click(J, '.channels-create-section');
    await waitFor(J, 'section dialog', "!!document.querySelector('#mgmt-dialog[open] input')");
    await setValue(J, '#mgmt-dialog[open] input', 'Later');
    await dialogAction(J, 'create-section');
    await until('section on host', async () => (await api('jamie', { op: 'list_channels' })).sections.some((s) => s.name === 'Later'));
    return !member || 'a member got the button';
  });

  for (const b of browsers) {
    const errs = b.pageErrors.filter((e) => !/ResizeObserver/.test(String(e)));
    check('no page errors (' + b.label + ')', errs.length === 0, JSON.stringify(errs.slice(0, 3)));
  }
} catch (e) {
  if (!e.done) check('suite', false, e.stack || e.message);
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.close();
}
const passed = results.filter(([, ok]) => ok).length;
console.log(`\nmanagement: ${passed}/${results.length} passed`);
process.exit(passed === results.length ? 0 : 1);
