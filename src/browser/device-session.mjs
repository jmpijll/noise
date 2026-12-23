// Remembered browser device session (RC17) & session-lock caller copy.
//
// Optional, explicit 7-day persistence for registered browser accounts.
// Default browser sign-in stays private to the tab (sessionStorage only).
// When opted in, the bearer token is sealed with a non-extractable Web Crypto
// AES-GCM key stored in IndexedDB (`noise-device-session-v1`), bound by AAD to
// this origin and the fixed expiry timestamp so reloads/restarts never extend
// the 7-day window and no plaintext bearer token is written to localStorage.
// The server enforces the matching 7-day lifetime when `remember_device: true`
// is sent on sign-in; expired local records are deleted immediately even when
// offline so they are never retained on disk.

export const REMEMBER_SESSION_MS = 7 * 24 * 60 * 60 * 1000;
const expiredLead = globalThis.window?.noiseMac?.request ? 'Your 7-day sign-in on this Mac ended'
  : globalThis.window?.__noiseDesktop
  ? 'Your 7-day sign-in on this PC ended'
  : 'Your 7-day sign-in on this browser ended';
export const EXPIRED_SESSION_MESSAGE = `${expiredLead}. Sign in again.`;

const DEVICE_SESSION_DB = 'noise-device-session-v1';
const DEVICE_SESSION_STORE = 'session';
const DEVICE_SESSION_KEY = 'current';
const GUEST_SESSION_KEY = 'guest';
const PENDING_JOIN_PREFIX = 'pending-join:';
const CLOCK_SKEW_TOLERANCE_MS = 5 * 60 * 1000;
const PIN_HEX = /^[a-f0-9]{64}$/i;
const GUEST_KINDS = new Set(['guest', 'pending-join']);

export function isRememberedWindowValid(
  createdAt,
  expiresAt,
  nowMs = Date.now(),
  maxDurationMs = REMEMBER_SESSION_MS,
) {
  if (!Number.isFinite(createdAt) || !Number.isFinite(expiresAt) || !Number.isFinite(nowMs)) return false;
  if (expiresAt <= createdAt) return false;
  if (expiresAt - createdAt > maxDurationMs) return false;
  if (nowMs >= expiresAt) return false;
  if (expiresAt - nowMs > maxDurationMs + CLOCK_SKEW_TOLERANCE_MS) return false;
  return true;
}

export function normalizeTabSession(raw, nowMs = Date.now()) {
  if (!raw || typeof raw !== 'object') return { status: 'none' };
  const token = typeof raw.token === 'string' && raw.token.length > 0 ? raw.token : '';
  const pin = typeof raw.pin === 'string' && PIN_HEX.test(raw.pin) ? raw.pin.toLowerCase() : '';
  if (!token || !pin) return { status: 'none' };
  if (raw.expiresAt == null) {
    return { status: 'valid', session: { token, pin, createdAt: null, expiresAt: null, remembered: false } };
  }
  const expiresAt = Number(raw.expiresAt);
  const createdAt = raw.createdAt == null ? expiresAt - REMEMBER_SESSION_MS : Number(raw.createdAt);
  if (!isRememberedWindowValid(createdAt, expiresAt, nowMs)) {
    return { status: 'expired', token, pin };
  }
  return { status: 'valid', session: { token, pin, createdAt, expiresAt, remembered: true } };
}

async function tokenDigestHex(token, cryptoApi = globalThis.crypto) {
  const hash = new Uint8Array(
    await cryptoApi.subtle.digest('SHA-256', new TextEncoder().encode(token)),
  );
  return Array.from(hash, (b) => b.toString(16).padStart(2, '0')).join('');
}

function sessionAad(origin, createdAt, expiresAt) {
  return new TextEncoder().encode(JSON.stringify({ v: 1, origin, createdAt, expiresAt }));
}

export async function sealRememberedSession(
  {
    token,
    pin,
    createdAt = Date.now(),
    expiresAt = createdAt + REMEMBER_SESSION_MS,
    origin = globalThis.location?.origin || '',
  },
  cryptoApi = globalThis.crypto,
) {
  if (typeof token !== 'string' || !token) throw Error('Invalid session token.');
  if (typeof pin !== 'string' || !PIN_HEX.test(pin)) throw Error('Invalid server pin.');
  if (!origin || !cryptoApi?.subtle) throw Error('Secure session storage is unavailable.');
  if (!isRememberedWindowValid(createdAt, expiresAt, createdAt)) throw Error('Invalid session window.');
  const normPin = pin.toLowerCase();
  const key = await cryptoApi.subtle.generateKey(
    { name: 'AES-GCM', length: 256 },
    false,
    ['encrypt', 'decrypt'],
  );
  const iv = cryptoApi.getRandomValues(new Uint8Array(12));
  const plaintext = new TextEncoder().encode(
    JSON.stringify({ token, pin: normPin, createdAt, expiresAt }),
  );
  const encrypted = await cryptoApi.subtle.encrypt(
    { name: 'AES-GCM', iv, additionalData: sessionAad(origin, createdAt, expiresAt) },
    key,
    plaintext,
  );
  return {
    v: 1,
    key,
    iv,
    ciphertext: new Uint8Array(encrypted),
    tokenHash: await tokenDigestHex(token, cryptoApi),
    createdAt,
    expiresAt,
  };
}

export async function openRememberedSessionRecord(
  record,
  {
    nowMs = Date.now(),
    origin = globalThis.location?.origin || '',
    cryptoApi = globalThis.crypto,
  } = {},
) {
  if (
    !record ||
    record.v !== 1 ||
    !record.key ||
    !(record.iv instanceof Uint8Array) ||
    record.iv.byteLength !== 12 ||
    !(record.ciphertext instanceof Uint8Array) ||
    !Number.isFinite(record.createdAt) ||
    !Number.isFinite(record.expiresAt) ||
    !origin ||
    !cryptoApi?.subtle
  ) {
    return { status: 'invalid' };
  }
  let parsed;
  try {
    const plain = await cryptoApi.subtle.decrypt(
      {
        name: 'AES-GCM',
        iv: record.iv,
        additionalData: sessionAad(origin, record.createdAt, record.expiresAt),
      },
      record.key,
      record.ciphertext,
    );
    parsed = JSON.parse(new TextDecoder().decode(plain));
  } catch {
    return { status: 'invalid' };
  }
  const token = typeof parsed?.token === 'string' ? parsed.token : '';
  const pin = typeof parsed?.pin === 'string' && PIN_HEX.test(parsed.pin) ? parsed.pin.toLowerCase() : '';
  if (
    !token ||
    !pin ||
    parsed.createdAt !== record.createdAt ||
    parsed.expiresAt !== record.expiresAt
  ) {
    return { status: 'invalid' };
  }
  if (!isRememberedWindowValid(record.createdAt, record.expiresAt, nowMs)) {
    return { status: 'expired', token, pin };
  }
  return {
    status: 'valid',
    session: {
      token,
      pin,
      createdAt: record.createdAt,
      expiresAt: record.expiresAt,
      remembered: true,
    },
  };
}

function idbReq(request) {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

async function openDeviceSessionDb(idb = globalThis.indexedDB) {
  if (!idb) return null;
  const req = idb.open(DEVICE_SESSION_DB, 1);
  req.onupgradeneeded = () => {
    if (!req.result.objectStoreNames.contains(DEVICE_SESSION_STORE)) {
      req.result.createObjectStore(DEVICE_SESSION_STORE);
    }
  };
  const db = await idbReq(req);
  db.onversionchange = () => db.close();
  return db;
}

async function withDeviceSessionStore(mode, fn, idb = globalThis.indexedDB) {
  const db = await openDeviceSessionDb(idb);
  if (!db) return null;
  try {
    const tx = db.transaction(DEVICE_SESSION_STORE, mode);
    const done = new Promise((resolve, reject) => {
      tx.oncomplete = resolve;
      tx.onabort = () => reject(tx.error || Error('session storage aborted'));
      tx.onerror = () => reject(tx.error || Error('session storage failed'));
    });
    // Avoid an unhandled rejection if `fn` throws before `await done`.
    done.catch(() => {});
    const out = await fn(tx.objectStore(DEVICE_SESSION_STORE));
    await done;
    return out;
  } finally {
    db.close();
  }
}

export async function saveRememberedSession({
  token,
  pin,
  nowMs = Date.now(),
  expiresAt = null,
  origin,
  cryptoApi,
  idb,
} = {}) {
  const maxExpiry = nowMs + REMEMBER_SESSION_MS;
  const boundedExpiry = Number.isFinite(expiresAt) && expiresAt > nowMs && expiresAt <= maxExpiry
    ? expiresAt
    : maxExpiry;
  const record = await sealRememberedSession(
    { token, pin, createdAt: nowMs, expiresAt: boundedExpiry, origin },
    cryptoApi,
  );
  await withDeviceSessionStore('readwrite', (store) => idbReq(store.put(record, DEVICE_SESSION_KEY)), idb);
  return {
    token,
    pin: pin.toLowerCase(),
    createdAt: record.createdAt,
    expiresAt: record.expiresAt,
    remembered: true,
  };
}

export async function loadRememberedSession({ nowMs = Date.now(), origin, cryptoApi, idb } = {}) {
  const record = await withDeviceSessionStore('readonly', (store) => idbReq(store.get(DEVICE_SESSION_KEY)), idb);
  if (!record) return { status: 'none' };
  const opened = await openRememberedSessionRecord(record, { nowMs, origin, cryptoApi });
  if (opened.status !== 'valid') {
    // Delete expired or corrupt records immediately, even when offline.
    await withDeviceSessionStore('readwrite', (store) => idbReq(store.delete(DEVICE_SESSION_KEY)), idb).catch(() => {});
  }
  return opened;
}

export async function forgetRememberedSession(token = null, { cryptoApi = globalThis.crypto, idb } = {}) {
  const targetHash = token && cryptoApi?.subtle ? await tokenDigestHex(token, cryptoApi) : null;
  await withDeviceSessionStore('readwrite', async (store) => {
    if (!targetHash) {
      await idbReq(store.delete(DEVICE_SESSION_KEY));
      return;
    }
    const existing = await idbReq(store.get(DEVICE_SESSION_KEY));
    if (existing && existing.tokenHash === targetHash) {
      await idbReq(store.delete(DEVICE_SESSION_KEY));
    }
  }, idb);
}

function guestCredentialAad(kind, origin, pin, digest) {
  return new TextEncoder().encode(JSON.stringify({ v: 1, kind, origin, pin, digest }));
}

function pendingJoinKey(pin, digest) {
  return `${PENDING_JOIN_PREFIX}${pin.toLowerCase()}:${digest}`;
}

export async function sealGuestCredential(
  {
    token,
    pin,
    digest = '',
    kind = 'guest',
    origin = globalThis.location?.origin || '',
  },
  cryptoApi = globalThis.crypto,
) {
  if (typeof token !== 'string' || !token) throw Error('Invalid guest token.');
  if (typeof pin !== 'string' || !PIN_HEX.test(pin)) throw Error('Invalid server pin.');
  if (typeof digest !== 'string') throw Error('Invalid invite digest.');
  if (!GUEST_KINDS.has(kind)) throw Error('Invalid guest credential kind.');
  if (!origin || !cryptoApi?.subtle) throw Error('Secure session storage is unavailable.');
  const normPin = pin.toLowerCase();
  const key = await cryptoApi.subtle.generateKey(
    { name: 'AES-GCM', length: 256 },
    false,
    ['encrypt', 'decrypt'],
  );
  const iv = cryptoApi.getRandomValues(new Uint8Array(12));
  const plaintext = new TextEncoder().encode(
    JSON.stringify({ token, pin: normPin, digest }),
  );
  const encrypted = await cryptoApi.subtle.encrypt(
    { name: 'AES-GCM', iv, additionalData: guestCredentialAad(kind, origin, normPin, digest) },
    key,
    plaintext,
  );
  return {
    v: 1,
    kind,
    key,
    iv,
    ciphertext: new Uint8Array(encrypted),
    tokenHash: await tokenDigestHex(token, cryptoApi),
    pin: normPin,
    digest,
  };
}

export async function openGuestCredentialRecord(
  record,
  {
    kind = 'guest',
    origin = globalThis.location?.origin || '',
    cryptoApi = globalThis.crypto,
  } = {},
) {
  if (
    !record ||
    record.v !== 1 ||
    record.kind !== kind ||
    !GUEST_KINDS.has(kind) ||
    !record.key ||
    !(record.iv instanceof Uint8Array) ||
    record.iv.byteLength !== 12 ||
    !(record.ciphertext instanceof Uint8Array) ||
    typeof record.pin !== 'string' ||
    !PIN_HEX.test(record.pin) ||
    typeof record.digest !== 'string' ||
    !origin ||
    !cryptoApi?.subtle
  ) {
    return { status: 'invalid' };
  }
  const normPin = record.pin.toLowerCase();
  let parsed;
  try {
    const plain = await cryptoApi.subtle.decrypt(
      {
        name: 'AES-GCM',
        iv: record.iv,
        additionalData: guestCredentialAad(kind, origin, normPin, record.digest),
      },
      record.key,
      record.ciphertext,
    );
    parsed = JSON.parse(new TextDecoder().decode(plain));
  } catch {
    return { status: 'invalid' };
  }
  const token = typeof parsed?.token === 'string' ? parsed.token : '';
  const pin = typeof parsed?.pin === 'string' && PIN_HEX.test(parsed.pin) ? parsed.pin.toLowerCase() : '';
  const digest = typeof parsed?.digest === 'string' ? parsed.digest : null;
  if (!token || pin !== normPin || digest !== record.digest) {
    return { status: 'invalid' };
  }
  return {
    status: 'valid',
    identity: { token, pin: normPin, digest },
  };
}

export async function saveProtectedGuest({ token, pin, digest = '', origin, cryptoApi, idb } = {}) {
  const record = await sealGuestCredential(
    { token, pin, digest, kind: 'guest', origin },
    cryptoApi,
  );
  const stored = await withDeviceSessionStore(
    'readwrite',
    (store) => idbReq(store.put(record, GUEST_SESSION_KEY)).then(() => true),
    idb,
  );
  if (!stored) throw Error('Secure session storage is unavailable.');
  return { token, pin: record.pin, digest: record.digest };
}

export async function loadProtectedGuest({ origin, cryptoApi, idb } = {}) {
  const record = await withDeviceSessionStore(
    'readonly',
    (store) => idbReq(store.get(GUEST_SESSION_KEY)),
    idb,
  );
  if (!record) return { status: 'none' };
  const opened = await openGuestCredentialRecord(record, { kind: 'guest', origin, cryptoApi });
  if (opened.status !== 'valid') {
    await withDeviceSessionStore(
      'readwrite',
      (store) => idbReq(store.delete(GUEST_SESSION_KEY)),
      idb,
    ).catch(() => {});
  }
  return opened;
}

export async function forgetProtectedGuest(token = null, { cryptoApi = globalThis.crypto, idb } = {}) {
  const targetHash = token && cryptoApi?.subtle ? await tokenDigestHex(token, cryptoApi) : null;
  await withDeviceSessionStore('readwrite', async (store) => {
    if (!targetHash) {
      await idbReq(store.delete(GUEST_SESSION_KEY));
      return;
    }
    const existing = await idbReq(store.get(GUEST_SESSION_KEY));
    if (existing && existing.tokenHash === targetHash) {
      await idbReq(store.delete(GUEST_SESSION_KEY));
    }
  }, idb);
}

export async function saveProtectedPendingJoin({ token, pin, digest, origin, cryptoApi, idb } = {}) {
  if (typeof digest !== 'string' || !digest) throw Error('Invalid invite digest.');
  const record = await sealGuestCredential(
    { token, pin, digest, kind: 'pending-join', origin },
    cryptoApi,
  );
  const key = pendingJoinKey(record.pin, record.digest);
  const stored = await withDeviceSessionStore(
    'readwrite',
    (store) => idbReq(store.put(record, key)).then(() => true),
    idb,
  );
  if (!stored) throw Error('Secure session storage is unavailable.');
  return { token, pin: record.pin, digest: record.digest };
}

export async function loadProtectedPendingJoin(pin, digest, { origin, cryptoApi, idb } = {}) {
  if (typeof pin !== 'string' || !PIN_HEX.test(pin) || typeof digest !== 'string' || !digest) {
    return { status: 'none' };
  }
  const key = pendingJoinKey(pin, digest);
  const record = await withDeviceSessionStore(
    'readonly',
    (store) => idbReq(store.get(key)),
    idb,
  );
  if (!record) return { status: 'none' };
  const opened = await openGuestCredentialRecord(record, { kind: 'pending-join', origin, cryptoApi });
  if (opened.status !== 'valid' || opened.identity.pin !== pin.toLowerCase() || opened.identity.digest !== digest) {
    await withDeviceSessionStore(
      'readwrite',
      (store) => idbReq(store.delete(key)),
      idb,
    ).catch(() => {});
    return { status: 'invalid' };
  }
  return opened;
}

export async function forgetProtectedPendingJoin(
  { pin, digest, token = null } = {},
  { cryptoApi = globalThis.crypto, idb } = {},
) {
  if (typeof pin !== 'string' || !PIN_HEX.test(pin) || typeof digest !== 'string' || !digest) return;
  const key = pendingJoinKey(pin, digest);
  const targetHash = token && cryptoApi?.subtle ? await tokenDigestHex(token, cryptoApi) : null;
  await withDeviceSessionStore('readwrite', async (store) => {
    if (!targetHash) {
      await idbReq(store.delete(key));
      return;
    }
    const existing = await idbReq(store.get(key));
    if (existing && existing.tokenHash === targetHash) {
      await idbReq(store.delete(key));
    }
  }, idb);
}

export function sessionLockCopy({ call = false, share = false, listenOnly = false, expired = false } = {}) {
  const lead = expired ? expiredLead : 'Your session ended';
  const expiredPrefix = expired ? `${lead}. ` : '';
  if (call && share) {
    return {
      banner: `${lead}, disconnected your voice call, and stopped your screen share. Saved public messages are read only.`,
      reauthNote: `${expiredPrefix}Your voice call and screen share were stopped. Signing in won’t rejoin or restart capture.`,
      resumedStatus: 'Signed in. Voice and screen sharing stay off until you restart them.',
    };
  }
  if (call) {
    return {
      banner: `${lead} and disconnected your voice call. Saved public messages are read only.`,
      reauthNote: listenOnly
        ? `${expiredPrefix}Your voice call was disconnected. Signing in won’t rejoin the call.`
        : `${expiredPrefix}Your voice call was disconnected. Signing in won’t rejoin or turn your microphone back on.`,
      resumedStatus: 'Signed in. Voice stays off until you rejoin.',
    };
  }
  if (share) {
    return {
      banner: `${lead} and stopped your screen share. Saved public messages are read only.`,
      reauthNote: `${expiredPrefix}Your screen share was stopped. Signing in won’t restart capture.`,
      resumedStatus: 'Signed in. Screen sharing stays off until you share again.',
    };
  }
  if (expired) {
    return {
      banner: `${lead}. Saved public messages are read only.`,
      reauthNote: `${lead}. Sign in again to continue.`,
      resumedStatus: '',
    };
  }
  return {
    banner: `${lead}. Saved public messages are read only.`,
    reauthNote: '',
    resumedStatus: '',
  };
}
