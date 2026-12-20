// W103. Run the actual role editor with a controlled host so acknowledgements
// and list responses can be delivered in either order, independent of latency.
// node scripts/browser/role-autosave.mjs [server binary]
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';

async function exerciseEditor() {
  const { createManagement } = await import('/client/management.mjs');
  const root = document.createElement('section');
  document.body.append(root);
  const q = selector => root.querySelector(selector);
  const sw = key => q('[data-perm="' + key + '"]');
  const check = (condition, label) => { if (!condition) throw Error(label); };
  const role = { name: 'Testers', role_id: 7, position: 2, color: null, permissions: [], member_ids: [] };
  const writes = [];
  let holdList;
  const store = {
    host(_, { op, ...fields }) {
      if (op === 'my_permissions') return { is_owner: true };
      if (op === 'list_roles') return holdList || { roles: [structuredClone(role)] };
      check(['set_role_permissions', 'update_role'].includes(op), 'Unexpected role operation ' + op);
      return new Promise((resolve, reject) => writes.push({ fields, resolve, reject }));
    },
  };
  const manager = createManagement({
    store: () => store, me: () => ({ rank: 'owner' }), members: () => [], refresh() {},
  });
  const refresh = (fresh = true) => manager.renderRoles(root, { fresh });
  const turn = () => new Promise(resolve => setTimeout(resolve, 0));
  const settle = async (ok = true) => {
    await turn();
    check(writes.length === 1, 'Expected one active write, saw ' + writes.length);
    const { fields, resolve, reject } = writes.shift();
    if (ok) {
      Object.assign(role, fields);
      resolve(structuredClone(fields));
    } else reject(Error('forbidden'));
    await turn();
    return fields;
  };
  const name = value => {
    const input = q('#role-name-input');
    input.value = value;
    input.dispatchEvent(new Event('input'));
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', cancelable: true }));
  };
  const color = value => q('[data-ctl="role:swatch:' + value + '"]').click();
  const saving = () => q('.role-state').textContent === 'Saving…';
  try {
    await refresh();
    // A read begun before the write may return after its acknowledgement.
    // Neither a repaint nor a cache hit may resurrect the previous set.
    const old = structuredClone(role);
    let release;
    holdList = new Promise(resolve => { release = resolve; });
    const waiting = refresh();
    holdList = null;
    sw('speak').click();
    await settle();
    release({ roles: [old] });
    await waiting;
    check(sw('speak').checked, 'A stale list undid an acknowledged switch');
    await refresh(false);
    check(sw('speak').checked, 'A stale cache undid an acknowledged switch');
    sw('stream').click();
    check((await settle()).permissions.includes('speak'), 'A subsequent toggle dropped the first grant');

    // The first acknowledgement equals the last requested value. It must
    // not clear the last request or expose the intervening value.
    for (const [label, change, matches] of [
      ['name', () => { name('A'); name('B'); name('A'); }, () => q('#role-name-input').value === 'A'],
      ['colour', () => { color('#e5484d'); color('none'); color('#e5484d'); }, () => q('[data-ctl="role:color"]').value === '#e5484d'],
      ['permission', () => { for (let i = 0; i < 3; i++) sw('move_members').click(); }, () => sw('move_members').checked],
    ]) {
      change();
      await settle();
      check(saving() && matches(), label + ' lost the last pending edit after the first acknowledgement');
      await settle();
      await refresh();
      check(saving() && matches(), label + ' briefly reverted on refresh');
      await settle();
      check(!saving() && matches(), label + ' did not finish');
    }

    sw('administrator').click();
    check(!sw('administrator').checked && document.activeElement.dataset.action === 'cancel', 'Grant before confirmation');
    await refresh(); // replace the opener while the confirmation is still up
    document.querySelector('#mgmt-dialog [data-action=grant]').click();
    check(sw('administrator').checked && saving(), 'Confirmed grant not shown while pending');
    await turn();
    sw('administrator').click();
    check(!document.querySelector('#mgmt-dialog').open, 'Turning a pending grant off asked for a second grant');
    await settle();
    check(!sw('administrator').checked && saving(), 'Grant acknowledgement displaced its pending revocation');
    await settle();
    check(!role.permissions.includes('administrator'), 'Revocation lost');
    sw('administrator').click();
    document.querySelector('#mgmt-dialog [data-action=grant]').click();
    await settle(false);
    await refresh();
    check(!sw('administrator').checked && q('[data-error=administrator]'), 'Refused grant appears active');
    sw('administrator').click();
    check(document.activeElement.dataset.action === 'cancel', 'Retry skipped grant confirmation');
    document.querySelector('#mgmt-dialog [data-action=cancel]').click();
    await turn();
    check(!sw('administrator').checked && !writes.length, 'Cancelled retry sent a grant');
    sw('administrator').click();
    document.querySelector('#mgmt-dialog [data-action=grant]').click();
    await settle();
    check(sw('administrator').checked && !q('[data-error=administrator]'), 'Confirmed retry failed');
    sw('administrator').click();
    await settle();

    name('Pending name');
    await settle(false);
    await refresh();
    check(q('#role-name-input').value === 'Pending name' && q('[data-error=name]'), 'Refused name lost');
    name('Pending name');
    await settle();
    check(role.name === 'Pending name' && !q('[data-error=name]'), 'Name retry failed');
    color('none');
    await settle(false);
    await refresh();
    q('[data-error=color] button').click();
    await settle();
    check(role.color === null && !q('[data-error=color]'), 'Clearing the colour could not be retried');
    sw('kick_members').click();
    sw('ban_members').click();
    await settle(false);
    check(!(await settle()).permissions.includes('kick_members'), 'A later write restored a refused grant');
    await refresh();
    check(q('[data-error=kick_members]') && !sw('kick_members').checked, 'Failed grant reported as saved');
    sw('kick_members').click();
    await settle();
    check(role.permissions.includes('kick_members') && !q('[data-error=kick_members]'), 'Permission retry failed');
    sw('speak').click();
    sw('speak').click();
    await settle(false);
    check(saving() && !q('[data-error=speak]'), 'Superseded failure displaced a pending edit');
    await settle();
    check(!writes.length && q('.role-state').textContent === 'Saved', 'Last edit did not settle');
  } finally {
    root.remove();
  }
}

installCleanup();
const host = await startDevUi({ port: 0, seed: 'demo', sessionFile: false, binary: process.argv[2], log: () => {} });
const b = await launchBrowser({ label: 'role-autosave', disableGpu: true });
try {
  await b.navigate(host.origin + '/client/');
  await b.evaluate('(' + exerciseEditor.toString() + ')()');
  console.log('Role autosave, refresh ordering, grant confirmation and retry passed');
} finally {
  await b.close().catch(() => {});
  await host.close();
}
