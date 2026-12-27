import { dateTime } from './dom.mjs';
import { askConfirm } from './extras.mjs';

// Invite listings contain usage metadata. The host checks revocation permission on every request.
export async function renderInviteManagement(root, store, signal, save, members = []) {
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
    const creators = new Map(members.map(m => [m.member_id, m.display_name]));
    const more = document.createElement('button');
    more.type = 'button';
    more.className = 'btn ghost';
    more.textContent = 'Load older invites';
    const status = document.createElement('p');
    const list = document.createElement('div');
    view.replaceChildren(list, more, status);
    function append(rows) {
      for (const invite of rows) {
        const { invite_id: id, creator_id: creator } = invite;
        const name = creators.get(creator);
        const title = name ? 'Invite from ' + name + ' (#' + id + ')' : 'Invite #' + id;
        const form = document.createElement('form');
        form.className = 'row';
        const text = document.createElement('div');
        const label = document.createElement('b');
        label.textContent = title;
        const terms = document.createElement('small');
        terms.textContent = invite.uses + '/' + (invite.max_uses ?? '∞') + ' uses · Expires ' + dateTime(invite.expires_at * 1000);
        text.append(label, terms);
        const revoke = document.createElement('button');
        revoke.type = 'submit';
        revoke.className = 'btn is-danger';
        revoke.textContent = 'Revoke';
        revoke.setAttribute('aria-label', 'Revoke ' + title);
        form.append(text, revoke);
        list.append(form);
        form.addEventListener('submit', async event => {
          event.preventDefault();
          if (!current() || revoke.disabled) return;
          const sure = await askConfirm({
            title: name ? 'Revoke the invite from ' + name + '?' : 'Revoke invite #' + id + '?',
            lead: '#' + id + ' · ' + terms.textContent + '. Anyone holding it will need a new invite.',
            action: 'Revoke', danger: true,
          });
          if (!sure || !current() || revoke.disabled) return;
          const submit = () => {
            if (!current() || !form.isConnected) return;
            if (!isActive(invite)) {
              revoke.disabled = true;
              terms.textContent = 'This invite is no longer active.';
              return;
            }
            return save(form, async () => {
              await store.host('account', { op: 'revoke_invite', invite_id: id });
              return () => {
                if (!current()) return;
                const next = form.nextElementSibling || form.previousElementSibling;
                form.remove();
                if (!list.childElementCount && more.hidden) status.textContent = 'No active invites.';
                (next?.querySelector('button') || (more.hidden ? root : more)).focus();
              };
            }, 'Invite revoked.', { draft: () => title, retry: submit });
          };
          submit();
        });
      }
      more.hidden = nextBefore == null;
      if (!list.childElementCount && more.hidden) status.textContent = 'No active invites.';
    }
    append(available);
    more.addEventListener('click', async () => {
      if (!current() || more.disabled || nextBefore == null) return;
      more.disabled = true;
      status.textContent = '';
      try {
        const page = await store.host('account', { op: 'list_invites', before_id: nextBefore });
        if (!current()) return;
        nextBefore = page.has_more ? page.next_before_id : null;
        const offset = list.childElementCount;
        append((page.invites || []).filter(isActive));
        (list.children[offset]?.querySelector('button') || (more.hidden ? root : more)).focus();
      } catch {
        if (current()) status.textContent = 'Couldn’t load older invites. Try again.';
      } finally { more.disabled = false; }
    });
  } catch {
    if (!current()) return;
    const retry = document.createElement('button');
    retry.type = 'button';
    retry.className = 'btn';
    retry.textContent = 'Retry';
    retry.onclick = () => {
      if (!current()) return;
      root.focus();
      renderInviteManagement(root, store, signal, save, members);
    };
    view.replaceChildren('Couldn’t load invites. ', retry);
  }
}
