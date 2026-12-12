import { askConfirm } from './extras.mjs';

// Invite listings contain usage metadata. The host checks revocation permission on every request.
export async function renderInviteManagement(root, store, signal, save, refreshing = false) {
  const view = document.createElement('div');
  view.setAttribute('aria-live', 'polite');
  view.textContent = 'Loading invites…';
  root.replaceChildren(view);
  const current = () => !signal?.aborted && view.parentElement === root && root.isConnected;
  try {
    const first = await store.host('account', { op: 'list_invites' });
    if (!current()) return;
    const isActive = (i) => {
      const now = Date.now() / 1000;
      return !i.revoked && i.expires_at > now && (i.max_uses == null || i.uses < i.max_uses);
    };
    const available = (first.invites || []).filter(isActive).sort((a, b) => b.invite_id - a.invite_id);
    let nextBefore = first.has_more ? first.next_before_id : null;
    if (!available.length && nextBefore == null) { view.textContent = 'No active invites.'; return; }
    const form = document.createElement('form');
    const label = document.createElement('label');
    label.textContent = 'Active invite';
    const select = document.createElement('select');
    const appendOptions = (rows) => {
      for (const i of rows) {
        const expiry = new Date(i.expires_at * 1000).toLocaleString();
        select.add(new Option(`#${i.invite_id} · ${i.uses}/${i.max_uses ?? '∞'} uses · expires ${expiry}`, i.invite_id));
      }
    };
    appendOptions(available);
    label.append(select);
    const revoke = document.createElement('button');
    revoke.type = 'submit';
    revoke.textContent = 'Revoke invite';
    form.append(label, revoke);
    if (nextBefore != null) {
      const more = document.createElement('button');
      more.type = 'button';
      more.className = 'btn ghost';
      more.textContent = 'Load older invites';
      more.addEventListener('click', async () => {
        if (!current() || more.disabled || nextBefore == null) return;
        more.disabled = true;
        try {
          const page = await store.host('account', { op: 'list_invites', before_id: nextBefore });
          if (!current()) return;
          appendOptions((page.invites || []).filter(isActive));
          nextBefore = page.has_more ? page.next_before_id : null;
          if (nextBefore == null) more.remove();
          else more.disabled = false;
        } catch (err) {
          if (current()) { more.disabled = false; view.append(document.createTextNode(' ' + err.message)); }
        }
      });
      form.append(more);
    }
    form.addEventListener('submit', async event => {
      event.preventDefault();
      if (!current() || revoke.disabled) return;
      const id = Number(select.value);
      const sure = await askConfirm({
        title: 'Revoke invite',
        lead: `Revoke invite #${id}? Anyone holding it will need a new invite.`,
        action: 'Revoke',
        danger: true,
      });
      if (!sure || !current() || revoke.disabled) return;
      const submit = () => save(form, async () => {
        await store.host('account', { op: 'revoke_invite', invite_id: id });
        return () => renderInviteManagement(root, store, signal, save, true);
      }, 'Invite revoked.', { draft: () => 'Invite #' + id, retry: submit });
      submit();
    });
    view.replaceChildren(form);
  } catch (error) {
    if (current()) view.textContent = error.message;
    if (refreshing) throw error;
  }
}
