import {
  saveProtectedGuest,
  loadProtectedGuest,
  forgetProtectedGuest,
  saveProtectedPendingJoin,
  loadProtectedPendingJoin,
  forgetProtectedPendingJoin,
} from './device-session.mjs';

// A browser invite keeps both the host fingerprint and the admission token in the URL fragment.
const guestKey = 'noise.web.guest.v1';
const pendingKey = 'noise.web.join.v1';
const PIN_HEX = /^[a-f0-9]{64}$/i;
// An invite to a voice room adds `~<channel id>`: after joining, the client
// opens that room (WP7). The host only sees the admission token. The one
// pattern for invites: shell.js reads it through NoiseShell (app.mjs).
export const inviteFragment = /^#([a-f0-9]{64})\.([A-Za-z0-9_-]{43,128})(?:~([1-9][0-9]{0,15}))?$/i;

let memoryGuest = null;
const memoryPending = new Map();

function readLegacy(key) {
  try {
    return JSON.parse(globalThis.localStorage?.getItem(key));
  } catch {
    return null;
  }
}
function removeLegacy(key) {
  try {
    globalThis.localStorage?.removeItem(key);
  } catch {}
}
function normalizeGuestIdentity(raw) {
  if (!raw || typeof raw !== 'object') return null;
  const token = typeof raw.token === 'string' && raw.token.length > 0 ? raw.token : '';
  const pin = typeof raw.pin === 'string' && PIN_HEX.test(raw.pin) ? raw.pin.toLowerCase() : '';
  if (!token || !pin) return null;
  const digest = typeof raw.digest === 'string' ? raw.digest : '';
  return { token, pin, digest };
}
// Migrate a legacy plaintext guest credential from localStorage into the
// protected IndexedDB/WebCrypto store (or Windows protected storage).
// - When `activeToken` is given (an existing session was already restored),
//   migrate ONLY if the legacy record matches that session; discard any
//   stale legacy record for another account without calling `saveProtectedGuest`
//   or `desktop.saveSession`.
// - When `discardOtherProtected` is true, also drop any stale protected guest
//   record in IndexedDB that does not match `activeToken` so it cannot resurface
//   after the active session later expires.
// - Only remove a matching legacy plaintext record after a protected copy is
//   confirmed, so a storage failure never locks an existing guest out.
export async function migrateLegacyGuest({
  activeToken = null,
  activePin = null,
  alreadyProtectedToken = null,
  discardOtherProtected = false,
  expectedPin = null,
  expectedDigest = null,
  origin,
  cryptoApi,
  idb,
  desktop = globalThis.window?.noiseMac ? null : globalThis.window?.__noiseDesktop,
} = {}) {
  const normActivePin = typeof activePin === 'string' && PIN_HEX.test(activePin) ? activePin.toLowerCase() : null;
  let discarded = false;
  if (activeToken != null && discardOtherProtected) {
    if (memoryGuest && (memoryGuest.token !== activeToken || (normActivePin && memoryGuest.pin !== normActivePin))) {
      memoryGuest = null;
    }
    try {
      const loaded = await loadProtectedGuest({ origin, cryptoApi, idb });
      if (
        loaded.status === 'valid' &&
        (loaded.identity.token !== activeToken || (normActivePin && loaded.identity.pin !== normActivePin))
      ) {
        await forgetProtectedGuest(loaded.identity.token, { cryptoApi, idb }).catch(() => {});
        discarded = true;
      }
    } catch {}
  }

  const legacy = normalizeGuestIdentity(readLegacy(guestKey));
  if (!legacy) {
    return discarded
      ? { identity: null, discarded: true, migrated: false, protectedSaved: false, desktopSaved: false }
      : null;
  }
  if (activeToken != null) {
    const matchesActive = legacy.token === activeToken && (!normActivePin || legacy.pin === normActivePin);
    if (!matchesActive) {
      removeLegacy(guestKey);
      return { identity: null, discarded: true, migrated: false, protectedSaved: false, desktopSaved: false };
    }
  } else {
    if (expectedPin != null) {
      const normExpectedPin = typeof expectedPin === 'string' && PIN_HEX.test(expectedPin) ? expectedPin.toLowerCase() : null;
      if (!normExpectedPin || legacy.pin !== normExpectedPin) return null;
    }
    if (expectedDigest != null && legacy.digest !== expectedDigest) return null;
  }

  let protectedSaved = false;
  try {
    await saveProtectedGuest({ ...legacy, origin, cryptoApi, idb });
    protectedSaved = true;
  } catch {}
  let desktopSaved = alreadyProtectedToken != null && alreadyProtectedToken === legacy.token;
  if (!desktopSaved && desktop?.saveSession) {
    try {
      await desktop.saveSession({ token: legacy.token, pin: legacy.pin });
      desktopSaved = true;
    } catch {}
  }
  if (protectedSaved || desktopSaved) removeLegacy(guestKey);
  return { identity: legacy, discarded: false, migrated: protectedSaved || desktopSaved, protectedSaved, desktopSaved };
}
export async function rememberedGuest(opts = {}) {
  const hasExpectedPin = opts.expectedPin != null;
  const normExpectedPin = typeof opts.expectedPin === 'string' && PIN_HEX.test(opts.expectedPin)
    ? opts.expectedPin.toLowerCase()
    : null;
  if (hasExpectedPin && !normExpectedPin) return null;
  const matches = (id) => !!id
    && (!normExpectedPin || id.pin === normExpectedPin)
    && (opts.expectedDigest == null || id.digest === opts.expectedDigest);
  const migrated = await migrateLegacyGuest(opts).catch(() => null);
  if (migrated?.identity && matches(migrated.identity)) {
    memoryGuest = migrated.identity;
    return migrated.identity;
  }
  try {
    const loaded = await loadProtectedGuest(opts);
    if (loaded.status === 'valid') {
      if (!hasExpectedPin && opts.expectedDigest == null) memoryGuest = loaded.identity;
      return matches(loaded.identity) ? loaded.identity : null;
    }
  } catch {}
  return matches(memoryGuest) ? memoryGuest : null;
}
export function forgetGuest(token = null, opts = {}) {
  if (!token || memoryGuest?.token === token) memoryGuest = null;
  const legacy = normalizeGuestIdentity(readLegacy(guestKey));
  if (!token || legacy?.token === token) removeLegacy(guestKey);
  return forgetProtectedGuest(token, opts).catch(() => {});
}
// Validate before navigation. Native transport ports need not be HTTPS
// ports, so only resolve those links on the matching web host.
export function serverDestination(value, here = location, requireInvite = false) {
  const input = value.trim();
  const invalid = () => Error(requireInvite ? 'Paste a Noise invite link.' : 'Enter an HTTPS server address or a Noise invite.');
  if (!input || /[\\\\\s]/.test(input)) throw invalid();
  let url;
  try {
    url = new URL(input.includes('://') ? input : 'https://' + input);
  } catch { throw invalid(); }
  if (url.username || url.password || !url.hostname) throw invalid();
  if (url.protocol === 'noise:') {
    if (url.pathname !== '/join' || !['', '?transport=tcp'].includes(url.search) || !url.hash) throw invalid();
    if (url.hostname.toLowerCase() !== here.hostname.toLowerCase()) throw Error('Open that server’s web address first, then paste the native invite there.');
    url = new URL('/client/' + url.hash, here.origin);
  }
  const loopback = ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname);
  if ((url.protocol !== 'https:' && !(loopback && url.protocol === 'http:')) ||
      url.search || !['/', '/client/', '/client'].includes(url.pathname)) throw invalid();
  if (requireInvite || url.hash) {
    const match = inviteFragment.exec(url.hash);
    if (!match || (match[3] && !Number.isSafeInteger(Number(match[3])))) throw invalid();
  }
  url.pathname = '/client/';
  return url;
}
export function inviteParts(value) {
  const link = serverDestination(value, location, true);
  if (link.origin !== location.origin) throw Error('Open this invite on its own server.');
  const [, pin, invite, room] = inviteFragment.exec(link.hash);
  return { pin: pin.toLowerCase(), invite, room: room ? Number(room) : null };
}
async function inviteDigest(invite) {
  const hash = new Uint8Array(
    await crypto.subtle.digest('SHA-256', new TextEncoder().encode(invite)),
  );
  return Array.from(hash, (b) => b.toString(16).padStart(2, '0')).join('');
}
// A join of this invite sent from this browser whose answer never arrived:
// the host may have spent the invite's last use on it, and retrying with the
// stored secret returns that membership.
const pendingSlot = ({ pin, digest }) => pendingKey + '.' + pin.toLowerCase() + '.' + digest;
async function pendingJoin(pin, digest, opts = {}) {
  const normPin = typeof pin === 'string' && PIN_HEX.test(pin) ? pin.toLowerCase() : '';
  if (!normPin || typeof digest !== 'string' || !digest) return null;
  const slot = pendingSlot({ pin: normPin, digest });
  const inMem = memoryPending.get(slot);
  if (inMem?.pin === normPin && inMem.digest === digest) return inMem;
  try {
    const loaded = await loadProtectedPendingJoin(normPin, digest, opts);
    if (loaded.status === 'valid') {
      memoryPending.set(slot, loaded.identity);
      for (const key of [slot, pendingKey]) {
        const raw = normalizeGuestIdentity(readLegacy(key));
        if (raw && raw.pin === normPin && raw.digest === digest && raw.token === loaded.identity.token) {
          removeLegacy(key);
        }
      }
      return loaded.identity;
    }
  } catch {}
  for (const key of [slot, pendingKey]) {
    const raw = normalizeGuestIdentity(readLegacy(key));
    if (raw && raw.pin === normPin && raw.digest === digest) {
      memoryPending.set(slot, raw);
      try {
        await saveProtectedPendingJoin({ ...raw, ...opts });
        removeLegacy(key);
      } catch {}
      return raw;
    }
  }
  return null;
}
async function savePending(identity, opts = {}) {
  const norm = normalizeGuestIdentity(identity);
  if (!norm || !norm.digest) return false;
  const slot = pendingSlot(norm);
  memoryPending.set(slot, norm);
  try {
    await saveProtectedPendingJoin({ ...norm, ...opts });
    removeLegacy(slot);
    if (normalizeGuestIdentity(readLegacy(pendingKey))?.token === norm.token) removeLegacy(pendingKey);
    return true;
  } catch {
    return false;
  }
}
function clearPending(identity, opts = {}) {
  const norm = normalizeGuestIdentity(identity);
  if (!norm) return Promise.resolve();
  const slot = norm.digest ? pendingSlot(norm) : null;
  if (slot && memoryPending.get(slot)?.token === norm.token) memoryPending.delete(slot);
  for (const key of slot ? [slot, pendingKey] : [pendingKey]) {
    if (normalizeGuestIdentity(readLegacy(key))?.token === norm.token) removeLegacy(key);
  }
  if (!norm.digest) return Promise.resolve();
  return forgetProtectedPendingJoin(norm, opts).catch(() => {});
}
export async function hasPendingJoin({ pin, invite }, opts = {}) {
  return !!(await pendingJoin(pin, await inviteDigest(invite), opts));
}
export async function rememberJoinedGuest(identity, opts = {}) {
  const norm = normalizeGuestIdentity(identity);
  if (!norm) return false;
  memoryGuest = norm;
  let protectedSaved = false;
  try {
    await saveProtectedGuest({ ...norm, ...opts });
    protectedSaved = true;
  } catch {
    // Clear any stale protected record for an older guest so it cannot resurface.
    await forgetProtectedGuest(null, opts).catch(() => {});
  }
  let desktopSaved = false;
  const desktop = opts.desktop === undefined && !globalThis.window?.noiseMac ? globalThis.window?.__noiseDesktop : opts.desktop;
  if (desktop?.saveSession) {
    try {
      await desktop.saveSession({ token: norm.token, pin: norm.pin });
      desktopSaved = true;
    } catch {}
  }
  if (protectedSaved || desktopSaved) {
    removeLegacy(guestKey);
  } else {
    const legacy = normalizeGuestIdentity(readLegacy(guestKey));
    if (legacy && legacy.token !== norm.token) removeLegacy(guestKey);
  }
  await clearPending(norm, opts);
  return protectedSaved || desktopSaved;
}
// A random per-browser-profile token (32 bytes, base64url, 43 chars). It is not
// derived from hardware or the person; the host only stores its hash, so a ban
// can refuse a fresh invite from the same browser profile. Clearing site data
// makes a new one, as a ban on a guest identity cannot do more than that.
export const DEVICE_ID_KEY = 'noise-device-id-v1';
const DEVICE_ID = /^[A-Za-z0-9_-]{16,128}$/;
let memoryDeviceId = null;
export function deviceId() {
  try {
    const stored = localStorage.getItem(DEVICE_ID_KEY);
    if (stored && DEVICE_ID.test(stored)) return stored;
  } catch {}
  if (!memoryDeviceId) {
    const bytes = crypto.getRandomValues(new Uint8Array(32));
    memoryDeviceId = btoa(String.fromCharCode(...bytes))
      .replaceAll('+', '-')
      .replaceAll('/', '_')
      .replaceAll('=', '');
  }
  try {
    localStorage.setItem(DEVICE_ID_KEY, memoryDeviceId);
  } catch {}
  return memoryDeviceId;
}
export async function redeemInvite(value, displayName) {
  const { pin, invite } = inviteParts(value);
  // Persist the same redemption secret before sending. A lost response or reload
  // can retry even after the host has consumed the last use of the invite.
  const digest = await inviteDigest(invite);
  return navigator.locks.request('noise-guest-join', async () => {
    const existing = await rememberedGuest({ expectedPin: pin, expectedDigest: digest, desktop: null });
    if (existing?.digest === digest && existing.pin === pin) return existing;
    let identity = await pendingJoin(pin, digest);
    if (!identity) {
      const bytes = crypto.getRandomValues(new Uint8Array(32));
      const token = btoa(String.fromCharCode(...bytes))
        .replaceAll('+', '-')
        .replaceAll('/', '_')
        .replaceAll('=', '');
      identity = { digest, pin, token };
      await savePending(identity);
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
          command: {
            op: 'join',
            invite,
            display_name: displayName,
            join_secret: identity.token,
            device_id: deviceId(),
          },
        },
      }),
    });
    const data = await response.json();
    // A refused invite, or a refused banned device, never admitted this
    // secret (a retry of an admitted one is answered with its membership),
    // so there is no join left to finish.
    if (data?.error === 'invite_unavailable' || data?.error === 'banned') await clearPending(identity);
    if (!response.ok || !data.ok) throw Error(data.error || 'Couldn’t join this server.');
    return identity;
  });
}
// ---- Invite preview (work package 11) ----------------------------------
// The invite page asks the host about a link before anything is typed. The
// request carries the pin from the link, so any answer other than
// `server_identity_changed` (HTTP 409) comes from the server the invite names.
// It spends no use and sends no session. Fields beyond `status`,
// `expires_at` and `remaining_uses` come from the extended preview
// (docs/ux-hillclimb/IMPLEMENTATION.md, WP11 host contract); an older host
// leaves them out and the page shows less.
export const INVITE_STATES = ['valid', 'expired', 'exhausted', 'revoked', 'unknown', 'unreachable', 'mismatch'];
const STATUS = { valid: 'valid', expired: 'expired', exhausted: 'exhausted', revoked: 'revoked', unknown: 'unknown' };
const RGBA_B64 = /^[A-Za-z0-9+/]{5460}[A-Za-z0-9+/=]{4}$/; // 32 × 32 × 4 bytes
const text = (v, max) => {
  if (typeof v !== 'string') return null;
  const t = v.trim();
  return t && [...t].length <= max && !/[\u0000-\u001f\u007f]/.test(t) ? t : null;
};
const count = (v) => (Number.isSafeInteger(v) && v >= 0 ? v : null);

// Host fields, typed and bounded. Everything here is shown as text only.
export function normalizePreview(r = {}) {
  const inviterName = text(r.inviter?.display_name, 32);
  const maxUses = count(r.max_uses);
  return {
    expiresAt: Number.isSafeInteger(r.expires_at) ? r.expires_at : null,
    remainingUses: count(r.remaining_uses),
    maxUses: maxUses && maxUses >= 1 ? maxUses : null,
    serverName: text(r.server?.name, 40),
    inviter: inviterName ? {
      name: inviterName,
      portrait: Number.isInteger(r.inviter.portrait) && r.inviter.portrait >= 0 && r.inviter.portrait <= 3 ? r.inviter.portrait : null,
      avatar: typeof r.inviter.avatar_rgba === 'string' && RGBA_B64.test(r.inviter.avatar_rgba) ? r.inviter.avatar_rgba : null,
    } : null,
    version: typeof r.version === 'string' && /^[0-9A-Za-z.+-]{1,32}$/.test(r.version) ? r.version : null,
    grantsOwner: r.grants_owner === true,
  };
}

// One HTTP answer to a preview request → { state, preview?, reason? }.
export function classifyPreview(httpStatus, data) {
  if (httpStatus === 409 && data?.error === 'server_identity_changed') return { state: 'mismatch' };
  const status = data?.ok === true ? STATUS[data.result?.status] : undefined;
  if (status) return { state: status, preview: normalizePreview(data.result) };
  if (data?.error === 'server_busy' || httpStatus === 503) return { state: 'unreachable', reason: 'busy' };
  if (data?.error === 'rate_limited' || httpStatus === 429) return { state: 'unreachable', reason: 'rate_limited' };
  return { state: 'unreachable', reason: 'error' };
}

export async function previewInvite({ pin, invite }, { timeout = 10000 } = {}) {
  let response;
  try {
    response = await fetch('/api/v1/request', {
      method: 'POST',
      credentials: 'omit',
      cache: 'no-store',
      redirect: 'error',
      signal: AbortSignal.timeout(timeout),
      headers: { 'Content-Type': 'application/json', 'X-Noise-Server-Pin': pin },
      body: JSON.stringify({ request: { area: 'account', command: { op: 'preview_invite', invite } } }),
    });
  } catch {
    return { state: 'unreachable', reason: 'network' };
  }
  let data = null;
  try { data = await response.json(); } catch {}
  return classifyPreview(response.status, data);
}

// Initials for a server mark: "After Hours" → "AH", "lan" → "LA".
export function serverInitials(name) {
  const words = (name || '').match(/[\p{L}\p{N}]+/gu) || [];
  if (!words.length) return '';
  const letters = words.length > 1 ? [words[0], words[1]].map((w) => [...w][0]) : [...words[0]].slice(0, 2);
  return letters.join('').toUpperCase();
}

const dayMonth = (locale) => new Intl.DateTimeFormat(locale, { day: 'numeric', month: 'short' });
function expiresIn(seconds, locale) {
  const rtf = new Intl.RelativeTimeFormat(locale, { numeric: 'always' });
  if (seconds < 3600) return rtf.format(Math.max(1, Math.round(seconds / 60)), 'minute');
  if (seconds < 48 * 3600) return rtf.format(Math.round(seconds / 3600), 'hour');
  return rtf.format(Math.round(seconds / 86400), 'day');
}
const plural = (n, one, many) => n + ' ' + (n === 1 ? one : many);

// Everything the card says for one state, as plain strings. Pure, so the
// copy and the fallbacks for an older host are unit-tested (scripts/test-invites.mjs).
// `pin` is null when the link itself is malformed (the host is never asked).
// `member`: this visitor already has a saved sign-in for this server.
// The copy is English, so dates and durations are too (en-GB: "28 Nov").
export function inviteView({ state: answer, preview = null, reason = null, resumed = false }, { host, pin = null, member = false, now = Date.now(), locale = 'en-GB' } = {}) {
  const p = preview || normalizePreview({});
  // A used-up invite says nothing about somebody who is already in: often
  // they are the one who used it.
  const state = member && answer === 'exhausted' ? 'valid' : answer;
  const known = ['valid', 'expired', 'exhausted', 'revoked', 'unknown'].includes(state) && !!pin;
  const usable = state === 'valid';
  const place = p.serverName || 'this server';
  const who = p.inviter?.name || 'the person who sent it';
  const Who = p.inviter?.name || 'The person who sent it';
  const named = state !== 'mismatch' && state !== 'unreachable';
  const view = {
    state,
    mark: p.serverName ? serverInitials(p.serverName) : '',
    title: (known && p.serverName) || host,
    address: host,
    by: p.inviter && named ? p.inviter.name + ' invited you to join'
      : state === 'loading' ? 'Checking your invite…'
      : member ? ''
      : resumed ? 'You started joining on this device'
      : usable ? 'You’re invited to join'
      : '',
    inviter: named ? p.inviter : null,
    signIn: 'Sign in to ' + place,
    button: member ? 'Join' : resumed ? 'Finish joining' : p.grantsOwner ? 'Join as the owner' : 'Join',
    form: usable,
    notice: null,
    // Behind the information button, except a changed key (`fold` false).
    trust: { mark: null, text: '', meta: '', terms: '', fold: true },
  };
  const notices = {
    expired: { tone: 'warn', icon: 'alert', title: 'Invite expired',
      body: (p.expiresAt != null ? 'It expired on ' + dayMonth(locale).format(p.expiresAt * 1000) + '. ' : '') + 'Ask ' + who + ' for a new link.' },
    exhausted: { tone: 'warn', icon: 'alert', title: 'Invite used up',
      body: (p.maxUses === 1 ? 'Its one use is taken.' : p.maxUses ? 'All ' + p.maxUses + ' uses are taken.' : 'All its uses are taken.') + ' Ask ' + who + ' for a new link.' },
    revoked: { tone: 'warn', icon: 'alert', title: 'Invite turned off', body: Who + ' or a moderator revoked this link.' },
    unknown: { tone: 'plain', icon: 'alert', title: 'Invite not recognised', body: host + ' doesn’t know this code. Check the whole link was copied.' },
    unreachable: { tone: 'plain', icon: 'server', title: 'Server not reachable', retry: true,
      body: reason === 'busy' ? host + ' is busy right now. Try again in a moment.'
        : reason === 'rate_limited' ? host + ' is limiting invite checks from this network. Try again in a minute.'
        : host + ' didn’t answer. It may be offline or blocked on this network.' },
    mismatch: { tone: 'danger', icon: 'shield', title: 'Not the server this invite is for',
      body: 'The address answered with a different server key. Don’t enter anything; tell ' + who + '.' },
  };
  view.notice = notices[state] || null;
  const key = pin ? 'key ' + pin.slice(0, 4) + '…' + pin.slice(-4) : '';
  const t = view.trust;
  if (known) { t.mark = 'ok'; t.text = 'Server key matches this invite'; }
  else if (state === 'mismatch') { t.mark = 'bad'; t.text = 'Server key doesn’t match this invite'; t.fold = false; }
  if (state !== 'loading') {
    t.meta = [known && p.version ? 'Noise ' + p.version : '', state === 'mismatch' && key ? 'expected ' + key : key].filter(Boolean).join(' · ');
  }
  if (usable) {
    const left = p.expiresAt != null ? p.expiresAt - now / 1000 : null;
    t.terms = [
      left != null && left > 0 ? 'invite expires ' + expiresIn(left, locale) : '',
      resumed ? 'finishing your earlier join'
        : p.remainingUses == null ? 'no use limit' : plural(p.remainingUses, 'use', 'uses') + ' left',
    ].filter(Boolean).join(' · ');
  }
  return view;
}

export async function makeInvite(current, expiry, uses, room = null) {
  const end = Math.floor(new Date(expiry).getTime() / 1000);
  if (!Number.isSafeInteger(end) || end <= Date.now() / 1000)
    throw Error('Choose a future expiry.');
  if (end > Date.now() / 1000 + 365 * 86400)
    throw Error('Choose an expiry within 365 days.');
  if (uses && (!Number.isInteger(Number(uses)) || Number(uses) < 1 || Number(uses) > 10000))
    throw Error('Choose 1 to 10,000 uses or leave blank for unlimited uses.');
  const result = await current.host('account', {
    op: 'create_invite',
    expires_at: end,
    max_uses: uses ? Number(uses) : null,
  });
  return location.origin + '/client/#' + current.pin + '.' + result.invite + (Number.isSafeInteger(room) ? '~' + room : '');
}
