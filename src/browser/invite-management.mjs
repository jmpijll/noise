// Invite listings contain usage metadata. The host checks revocation permission on every request.
export async function renderInviteManagement(root, store, signal) {
  const view = document.createElement('div');
  view.setAttribute('aria-live', 'polite');
  view.textContent = 'Loading invites…';
  root.replaceChildren(view);
  const current = () => !signal?.aborted && view.parentElement === root && root.isConnected;
  try {
    const { invites } = await store.host('account', { op: 'list_invites' });
    if (!current()) return;
    const now = Date.now() / 1000;
    const available = invites.filter(i => !i.revoked && i.expires_at > now && (i.max_uses == null || i.uses < i.max_uses));
    if (!available.length) { view.textContent = 'No active invites.'; return; }
    const form = document.createElement('form');
    const label = document.createElement('label');
    label.textContent = 'Active invite';
    const select = document.createElement('select');
    for (const i of available.reverse()) {
      const expiry = new Date(i.expires_at * 1000).toLocaleString();
      select.add(new Option(`#${i.invite_id} · ${i.uses}/${i.max_uses ?? '∞'} uses · expires ${expiry}`, i.invite_id));
    }
    label.append(select);
    const revoke = document.createElement('button');
    revoke.type = 'submit';
    revoke.textContent = 'Revoke invite';
    const status = document.createElement('p');
    status.setAttribute('role', 'status');
    form.append(label, revoke, status);
    form.addEventListener('submit', async event => {
      event.preventDefault();
      if (!current() || revoke.disabled) return;
      const id = Number(select.value);
      if (!window.confirm(`Revoke invite #${id}? Anyone holding it will need a new invite.`)) return;
      revoke.disabled = select.disabled = true;
      try {
        await store.host('account', { op: 'revoke_invite', invite_id: id });
        if (current()) await renderInviteManagement(root, store, signal);
      } catch (error) {
        if (current()) { status.textContent = error.message; revoke.disabled = select.disabled = false; }
      }
    });
    view.replaceChildren(form);
  } catch (error) {
    if (current()) view.textContent = error.message;
  }
}
