// A browser invite keeps both the host fingerprint and the admission token in the URL fragment.
const guestKey = 'noise.web.guest.v1';
const pendingKey = 'noise.web.join.v1';
const inviteFragment = /^#([a-f0-9]{64})\.([A-Za-z0-9_-]{43,128})$/i;

function read(key) {
  try {
    return JSON.parse(localStorage.getItem(key));
  } catch {
    return null;
  }
}
export function rememberedGuest() {
  return read(guestKey);
}
export function forgetGuest(token) {
  if (read(guestKey)?.token === token) localStorage.removeItem(guestKey);
}
export function inviteParts(value) {
  let link;
  try {
    link = new URL(value.trim());
  } catch {
    throw Error('Paste a Noise invite link.');
  }
  const native =
    link.protocol === 'noise:' &&
    link.pathname === '/join' &&
    ['', '?transport=tcp'].includes(link.search);
  const web = link.origin === location.origin && link.pathname === '/client/' && !link.search;
  const match = inviteFragment.exec(link.hash);
  if (!match || (!web && !native) || link.username || link.password)
    throw Error('Open the invite on its host or paste a native Noise invite here.');
  return { pin: match[1].toLowerCase(), invite: match[2] };
}
export async function redeemInvite(value, displayName) {
  const { pin, invite } = inviteParts(value);
  // Persist the same redemption secret before sending. A lost response or reload
  // can retry even after the host has consumed the last use of the invite.
  const hash = new Uint8Array(
    await crypto.subtle.digest('SHA-256', new TextEncoder().encode(invite)),
  );
  const digest = Array.from(hash, (b) => b.toString(16).padStart(2, '0')).join('');
  return navigator.locks.request('noise-guest-join', async () => {
    const existing = rememberedGuest();
    if (existing?.digest === digest && existing.pin === pin) return existing;
    let identity = read(pendingKey);
    if (!identity || identity.digest !== digest || identity.pin !== pin) {
      const bytes = crypto.getRandomValues(new Uint8Array(32));
      const token = btoa(String.fromCharCode(...bytes))
        .replaceAll('+', '-')
        .replaceAll('/', '_')
        .replaceAll('=', '');
      identity = { digest, pin, token };
      localStorage.setItem(pendingKey, JSON.stringify(identity));
    }
    const response = await fetch('/api/v1/request', {
      method: 'POST',
      credentials: 'omit',
      cache: 'no-store',
      redirect: 'error',
      signal: AbortSignal.timeout(15000),
      headers: { 'Content-Type': 'application/json', 'X-Noise-Server-Pin': pin },
      body: JSON.stringify({
        request: {
          area: 'account',
          command: { op: 'join', invite, display_name: displayName, join_secret: identity.token },
        },
      }),
    });
    const data = await response.json();
    if (!response.ok || !data.ok) throw Error(data.error || 'Could not join this host.');
    const saved = { token: identity.token, pin, digest };
    localStorage.setItem(guestKey, JSON.stringify(saved));
    localStorage.removeItem(pendingKey);
    return saved;
  });
}
export async function makeInvite(current, expiry, uses) {
  const end = Math.floor(new Date(expiry).getTime() / 1000);
  if (!Number.isSafeInteger(end) || end <= Date.now() / 1000)
    throw Error('Choose a future expiry.');
  const result = await current.host('account', {
    op: 'create_invite',
    expires_at: end,
    max_uses: uses ? Number(uses) : null,
  });
  return location.origin + '/client/#' + current.pin + '.' + result.invite;
}
