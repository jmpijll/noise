// Unit tests for the invite page's pure parts (src/browser/invites.mjs):
// classifying a preview answer, bounding the host's fields, and the copy of
// every state with and without the extended preview (UX work package 11).
// The page itself is covered by scripts/browser/invites.mjs in headless Chromium.
//
//   node --test --test-isolation=none scripts/test-invites.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  serverDestination,
  classifyPreview,
  normalizePreview,
  inviteView,
  serverInitials,
  INVITE_STATES,
  migrateLegacyGuest,
  rememberedGuest,
  rememberJoinedGuest,
  forgetGuest,
  hasPendingJoin,
  makeInvite,
} from '../src/browser/invites.mjs';

test('server and join forms preserve a pinned room and reject invalid destinations', () => {
  const here = new URL('https://noise.example/client/');
  const fragment = '#' + 'a'.repeat(64) + '.' + 'b'.repeat(43) + '~42';
  for (const base of ['noise.example', here.origin + '/client', here.href, 'noise://noise.example:47990/join?transport=tcp']) {
    assert.equal(serverDestination(base + fragment, here, true).href, here.href + fragment);
  }
  assert.equal(serverDestination('https://elsewhere.example/' + fragment, here).origin, 'https://elsewhere.example');
  for (const base of ['http://noise.example', 'https://user@noise.example', here.href + '?query', 'noise://elsewhere.example/join', 'file:///client/']) {
    assert.throws(() => serverDestination(base + fragment, here, true));
  }
  assert.throws(() => serverDestination(here.href, here, true));
  assert.throws(() => serverDestination(here.href + fragment + '9999999999999999', here));
});

test('invite limits are checked before contacting the server', async () => {
  const tomorrow = new Date(Date.now() + 86400000);
  const later = new Date(Date.now() + 366 * 86400000);
  const current = { host: () => assert.fail('invalid invite submitted') };
  await assert.rejects(makeInvite(current, later, ''), /365 days/);
  for (const uses of ['0', '1.2', '10001']) await assert.rejects(makeInvite(current, tomorrow, uses), /10,000/);
});
import {
  sealGuestCredential,
  openGuestCredentialRecord,
  saveProtectedGuest,
  loadProtectedGuest,
  saveProtectedPendingJoin,
  loadProtectedPendingJoin,
} from '../src/browser/device-session.mjs';

const host = 'afterhours.example';
const pin = '209c' + '0'.repeat(56) + '7752';
const now = Date.UTC(2026, 11, 6, 12);
const sec = (ms) => Math.floor(ms / 1000);
const full = {
  status: 'valid', expires_at: sec(now) + 6 * 86400 + 600, remaining_uses: 4, max_uses: 5,
  server: { name: 'After Hours' }, inviter: { display_name: 'Mara', portrait: 1 },
  counts: { online: 5, members: 9, live_streams: 1 }, version: '1.4.4', grants_owner: false,
};
const view = (result, extra = {}) => inviteView(result, { host, pin, now, ...extra });
const ok = (result) => classifyPreview(200, { ok: true, result });

test('classifies every answer into one of the states', () => {
  assert.deepEqual(INVITE_STATES, ['valid', 'expired', 'exhausted', 'revoked', 'unknown', 'unreachable', 'mismatch']);
  for (const status of ['valid', 'expired', 'exhausted', 'revoked', 'unknown']) assert.equal(ok({ status }).state, status);
  assert.deepEqual(classifyPreview(409, { ok: false, error: 'server_identity_changed' }), { state: 'mismatch' });
  assert.deepEqual(classifyPreview(503, { ok: false, error: 'server_busy' }), { state: 'unreachable', reason: 'busy' });
  assert.deepEqual(classifyPreview(200, { ok: false, error: 'server_busy' }), { state: 'unreachable', reason: 'busy' });
  assert.deepEqual(classifyPreview(200, { ok: false, error: 'rate_limited' }), { state: 'unreachable', reason: 'rate_limited' });
  assert.deepEqual(classifyPreview(429, null), { state: 'unreachable', reason: 'rate_limited' });
  assert.deepEqual(classifyPreview(403, { ok: false, error: 'cross_origin_forbidden' }), { state: 'unreachable', reason: 'error' });
  assert.deepEqual(classifyPreview(200, { ok: true, result: { status: 'surprise' } }), { state: 'unreachable', reason: 'error' });
  assert.deepEqual(classifyPreview(502, null), { state: 'unreachable', reason: 'error' });
  // A 409 for anything else is not a key mismatch.
  assert.equal(classifyPreview(409, { ok: false, error: 'conflict' }).state, 'unreachable');
});

test('host fields are typed and bounded before they are shown', () => {
  const p = normalizePreview(full);
  assert.equal(p.serverName, 'After Hours');
  assert.deepEqual(p.inviter, { name: 'Mara', portrait: 1, avatar: null });
  assert.equal(p.counts, undefined, 'the card shows no presence, so none is kept');
  assert.equal(p.version, '1.4.4');
  const bad = normalizePreview({
    status: 'valid', expires_at: 1.5, remaining_uses: -1, max_uses: 0,
    server: { name: 'x'.repeat(41) }, inviter: { display_name: 'Ma\nra', portrait: 9, avatar_rgba: 'AAAA' },
    counts: { online: -2, members: '9', live_streams: null }, version: '<b>1</b>', grants_owner: 'yes',
  });
  assert.deepEqual(bad, {
    expiresAt: null, remainingUses: null, maxUses: null, serverName: null, inviter: null,
    version: null, grantsOwner: false,
  });
  const avatar = 'A'.repeat(5464);
  assert.equal(normalizePreview({ inviter: { display_name: 'Mara', avatar_rgba: avatar } }).inviter.avatar, avatar);
  assert.equal(normalizePreview({ inviter: { display_name: 'Mara', avatar_rgba: avatar + 'A' } }).inviter.avatar, null);
});

test('the valid card with the extended preview: who, where, Join', () => {
  const v = view(ok(full));
  assert.equal(v.mark, 'AH');
  assert.equal(v.title, 'After Hours');
  assert.equal(v.address, host);
  assert.equal(v.by, 'Mara invited you to join');
  assert.equal(v.signIn, 'Sign in to After Hours');
  assert.equal(v.button, 'Join');
  assert.equal(v.form, true);
  assert.equal(v.notice, null);
  // No presence, no guest explanation, no name help.
  for (const gone of ['stats', 'help', 'saved']) assert.equal(v[gone], undefined, gone);
  assert.deepEqual(v.trust, {
    mark: 'ok', text: 'Server key matches this invite',
    meta: 'Noise 1.4.4 · key 209c…7752', terms: 'invite expires in 6 days · 4 uses left', fold: true,
  });
  assert.equal(view(ok({ ...full, grants_owner: true })).button, 'Join as the owner');
  assert.equal(view(ok({ ...full, remaining_uses: null, max_uses: null })).trust.terms, 'invite expires in 6 days · no use limit');
  assert.equal(view(ok({ ...full, expires_at: sec(now) + 5400, remaining_uses: 1 })).trust.terms, 'invite expires in 2 hours · 1 use left');
  assert.equal(view(ok({ ...full, expires_at: sec(now) + 600 })).trust.terms, 'invite expires in 10 minutes · 4 uses left');
});

test('an older host: only status, expiry and uses', () => {
  const v = view(ok({ status: 'valid', expires_at: full.expires_at, remaining_uses: 4 }));
  assert.equal(v.mark, '');
  assert.equal(v.title, host);
  assert.equal(v.by, 'You’re invited to join');
  assert.equal(v.inviter, null);
  assert.equal(v.signIn, 'Sign in to this server');
  assert.deepEqual(v.trust, { mark: 'ok', text: 'Server key matches this invite', meta: 'key 209c…7752', terms: 'invite expires in 6 days · 4 uses left', fold: true });
});

test('a visitor who is signed in here: Join, unless the link is dead', () => {
  const mine = (result) => view(result, { member: true });
  assert.equal(mine(ok(full)).button, 'Join');
  assert.equal(mine(ok({ ...full, grants_owner: true })).button, 'Join', 'their membership is what it is');
  assert.equal(view(ok(full), { member: true }).form, true);
  // A guest coming back often used the one use themselves.
  const spent = mine(ok({ status: 'exhausted', max_uses: 1, remaining_uses: 0 }));
  assert.equal(spent.state, 'valid');
  assert.equal(spent.notice, null);
  assert.equal(spent.by, '');
  assert.equal(spent.button, 'Join');
  // Expired, revoked, unknown and a changed key stay in full view and block.
  for (const status of ['expired', 'revoked', 'unknown']) {
    assert.equal(mine(ok({ status })).form, false, status);
    assert.ok(mine(ok({ status })).notice, status);
  }
  assert.equal(mine({ state: 'mismatch' }).form, false);
});

test('the six states and their next steps', () => {
  const expired = view(ok({ status: 'expired', expires_at: sec(Date.UTC(2026, 10, 28, 12)), remaining_uses: 2 }));
  assert.deepEqual(expired.notice, { tone: 'warn', icon: 'alert', title: 'Invite expired', body: 'It expired on 28 Nov. Ask the person who sent it for a new link.' });
  assert.equal(view(ok({ status: 'exhausted', max_uses: 5, remaining_uses: 0 })).notice.body, 'All 5 uses are taken. Ask the person who sent it for a new link.');
  assert.equal(view(ok({ status: 'exhausted', remaining_uses: 0 })).notice.body, 'All its uses are taken. Ask the person who sent it for a new link.');
  assert.equal(view(ok({ status: 'exhausted', max_uses: 1 })).notice.body, 'Its one use is taken. Ask the person who sent it for a new link.');
  assert.deepEqual(view(ok({ status: 'revoked' })).notice, { tone: 'warn', icon: 'alert', title: 'Invite turned off', body: 'The person who sent it or a moderator revoked this link.' });
  assert.deepEqual(view(ok({ status: 'unknown' })).notice, { tone: 'plain', icon: 'alert', title: 'Invite not recognised', body: 'afterhours.example doesn’t know this code. Check the whole link was copied.' });
  assert.deepEqual(view({ state: 'unreachable', reason: 'network' }).notice, { tone: 'plain', icon: 'server', title: 'Server not reachable', retry: true, body: 'afterhours.example didn’t answer. It may be offline or blocked on this network.' });
  assert.match(view({ state: 'unreachable', reason: 'busy' }).notice.body, /is busy right now/);
  assert.match(view({ state: 'unreachable', reason: 'rate_limited' }).notice.body, /limiting invite checks/);
  assert.deepEqual(view({ state: 'mismatch' }).notice, { tone: 'danger', icon: 'shield', title: 'Not the server this invite is for', body: 'The address answered with a different server key. Don’t enter anything; tell the person who sent it.' });
  // If a host does name the inviter on a dead link, the copy uses it (the mockup's wording).
  const named = (status, extra = {}) => view(ok({ status, inviter: { display_name: 'Mara' }, ...extra })).notice.body;
  assert.equal(named('expired', { expires_at: sec(Date.UTC(2026, 10, 28, 12)) }), 'It expired on 28 Nov. Ask Mara for a new link.');
  assert.equal(named('exhausted', { max_uses: 5 }), 'All 5 uses are taken. Ask Mara for a new link.');
  assert.equal(named('revoked'), 'Mara or a moderator revoked this link.');
  for (const state of ['expired', 'exhausted', 'revoked', 'unknown', 'unreachable', 'mismatch']) {
    const v = state === 'unreachable' || state === 'mismatch' ? view({ state }) : view(ok({ ...full, status: state }));
    assert.equal(v.form, false, state + ' replaces the join section');
    assert.equal(v.trust.terms, '', state + ' shows no terms');
  }
});

test('details: what was verified, and only a changed key in the open', () => {
  assert.deepEqual(view({ state: 'loading' }).trust, { mark: null, text: '', meta: '', terms: '', fold: true });
  assert.deepEqual(view({ state: 'mismatch' }).trust, { mark: 'bad', text: 'Server key doesn’t match this invite', meta: 'expected key 209c…7752', terms: '', fold: false });
  assert.deepEqual(view({ state: 'unreachable', reason: 'network' }).trust, { mark: null, text: '', meta: 'key 209c…7752', terms: '', fold: true });
  // A malformed link: the host was never asked, nothing is claimed.
  const malformed = inviteView({ state: 'unknown' }, { host, pin: null, now });
  assert.deepEqual(malformed.trust, { mark: null, text: '', meta: '', terms: '', fold: true });
  assert.equal(malformed.address, host);
  assert.equal(malformed.notice.title, 'Invite not recognised');
  // A mismatched or unreachable server names nothing it sent.
  assert.equal(view({ state: 'mismatch', preview: normalizePreview(full) }).title, host);
  assert.equal(view({ state: 'mismatch', preview: normalizePreview(full) }).inviter, null);
});

test('server initials', () => {
  assert.equal(serverInitials('After Hours'), 'AH');
  assert.equal(serverInitials('lan'), 'LA');
  assert.equal(serverInitials('  the   build club '), 'TB');
  assert.equal(serverInitials('Ölbar 9'), 'Ö9');
  assert.equal(serverInitials(''), '');
  assert.equal(serverInitials('—'), '');
});

// Minimal in-memory IndexedDB stub for Node unit tests of protected guest storage.
function makeFakeIdb({ failOpen = false, failPut = false } = {}) {
  const stores = new Map();
  const makeReq = (run) => {
    const req = {};
    queueMicrotask(() => {
      try {
        req.result = run();
        req.onsuccess?.();
      } catch (err) {
        req.error = err;
        req.onerror?.();
      }
    });
    return req;
  };
  return {
    stores,
    open(name) {
      if (failOpen) throw new Error('Simulated IDB open failure');
      const req = {};
      queueMicrotask(() => {
        if (!stores.has(name)) stores.set(name, new Map());
        const dbMap = stores.get(name);
        const db = {
          objectStoreNames: { contains: (s) => dbMap.has(s) },
          createObjectStore(s) {
            if (!dbMap.has(s)) dbMap.set(s, new Map());
          },
          transaction(storeName) {
            const map = dbMap.get(storeName);
            const tx = { oncomplete: null, onabort: null, onerror: null, error: null };
            let pending = 0;
            const finish = () => {
              if (pending === 0) queueMicrotask(() => tx.oncomplete?.());
            };
            const wrap = (fn) => {
              pending++;
              return makeReq(() => {
                try {
                  const res = fn();
                  pending--;
                  finish();
                  return res;
                } catch (err) {
                  pending--;
                  tx.error = err;
                  queueMicrotask(() => tx.onerror?.());
                  throw err;
                }
              });
            };
            return Object.assign(tx, {
              objectStore() {
                return {
                  get: (k) => wrap(() => map.get(k)),
                  put: (v, k) => wrap(() => {
                    if (failPut) throw new Error('Simulated IDB quota');
                    map.set(k, v);
                    return k;
                  }),
                  delete: (k) => wrap(() => { map.delete(k); }),
                };
              },
            });
          },
          close() {},
        };
        req.result = db;
        req.onupgradeneeded?.();
        req.onsuccess?.();
      });
      return req;
    },
  };
}

function makeFakeLocalStorage() {
  const map = new Map();
  return {
    map,
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => { map.set(k, String(v)); },
    removeItem: (k) => { map.delete(k); },
  };
}

test('sealGuestCredential encrypts with a non-extractable key bound to origin, kind, pin and digest', async () => {
  const token = 'GuestSecretToken_' + 'g'.repeat(30);
  const origin = 'https://afterhours.example';
  const record = await sealGuestCredential({ token, pin: pin.toUpperCase(), digest: 'd1', kind: 'guest', origin });
  assert.equal(record.v, 1);
  assert.equal(record.kind, 'guest');
  assert.equal(record.key.extractable, false, 'Web Crypto key must be non-extractable');
  assert.equal(record.iv.byteLength, 12);
  assert.equal(Buffer.from(record.ciphertext).toString('utf8').includes(token), false);
  assert.equal(JSON.stringify({ ...record, ciphertext: undefined }).includes(token), false);

  const opened = await openGuestCredentialRecord(record, { kind: 'guest', origin });
  assert.deepEqual(opened, { status: 'valid', identity: { token, pin, digest: 'd1' } });

  // Wrong kind, wrong origin, or tampered digest must fail AAD verification.
  assert.equal((await openGuestCredentialRecord(record, { kind: 'pending-join', origin })).status, 'invalid');
  assert.equal((await openGuestCredentialRecord(record, { kind: 'guest', origin: 'https://other.example' })).status, 'invalid');
  assert.equal((await openGuestCredentialRecord({ ...record, digest: 'tampered' }, { kind: 'guest', origin })).status, 'invalid');
});

test('guest storage migrates legacy localStorage safely, preserves on failure, and supports Windows and token-scoped logout', async () => {
  const prevStorage = globalThis.localStorage;
  const origin = 'https://afterhours.example';
  const token1 = 'GuestLegacyTok_' + 'a'.repeat(30);
  const token2 = 'GuestFreshTok_' + 'b'.repeat(30);
  try {
    // 1. Successful migration from legacy localStorage -> protected IndexedDB removes plaintext localStorage.
    const ls1 = makeFakeLocalStorage();
    globalThis.localStorage = ls1;
    const idb1 = makeFakeIdb();
    ls1.setItem('noise.web.guest.v1', JSON.stringify({ token: token1, pin, digest: 'legacy-1' }));

    const restored = await rememberedGuest({ origin, idb: idb1, desktop: null });
    assert.deepEqual(restored, { token: token1, pin, digest: 'legacy-1' });
    assert.equal(ls1.getItem('noise.web.guest.v1'), null, 'plaintext legacy record removed after protected save');
    const idbLoaded = await loadProtectedGuest({ origin, idb: idb1 });
    assert.deepEqual(idbLoaded, { status: 'valid', identity: { token: token1, pin, digest: 'legacy-1' } });
    assert.equal(idb1.stores.get('noise-device-session-v1').get('session').get('current'), undefined, 'guest uses distinct key from registered session');

    // Token-scoped forget preserves a different token and deletes the matching one.
    await forgetGuest('wrong-token', { idb: idb1 });
    assert.equal((await loadProtectedGuest({ origin, idb: idb1 })).status, 'valid');
    await forgetGuest(token1, { idb: idb1 });
    assert.equal((await loadProtectedGuest({ origin, idb: idb1 })).status, 'none');

    // 2. Failing protected storage during migration keeps legacy localStorage intact and never locks the user out.
    const ls2 = makeFakeLocalStorage();
    globalThis.localStorage = ls2;
    const brokenIdb = makeFakeIdb({ failOpen: true });
    ls2.setItem('noise.web.guest.v1', JSON.stringify({ token: token1, pin, digest: 'legacy-2' }));

    const migratedFail = await migrateLegacyGuest({ origin, idb: brokenIdb, desktop: null });
    assert.deepEqual(migratedFail.identity, { token: token1, pin, digest: 'legacy-2' });
    assert.equal(migratedFail.migrated, false);
    assert.ok(ls2.getItem('noise.web.guest.v1'), 'legacy record kept when protected storage fails so user is not locked out');
    await forgetGuest(null, { idb: brokenIdb });

    // 3. On Windows, alreadyProtectedToken or desktop.saveSession safely removes legacy plaintext even if IDB fails.
    const ls3 = makeFakeLocalStorage();
    globalThis.localStorage = ls3;
    const savedDesktop = [];
    ls3.setItem('noise.web.guest.v1', JSON.stringify({ token: token1, pin, digest: 'win-1' }));
    const winMig = await migrateLegacyGuest({
      origin,
      idb: brokenIdb,
      desktop: { saveSession: async (s) => { savedDesktop.push(s); } },
    });
    assert.equal(winMig.migrated, true);
    assert.equal(winMig.desktopSaved, true);
    assert.deepEqual(savedDesktop, [{ token: token1, pin }]);
    assert.equal(ls3.getItem('noise.web.guest.v1'), null);

    // 4. Fresh rememberJoinedGuest writes protected IDB only (no plaintext localStorage) and never throws on storage failure.
    const ls4 = makeFakeLocalStorage();
    globalThis.localStorage = ls4;
    const idb4 = makeFakeIdb();
    const okSaved = await rememberJoinedGuest({ token: token2, pin, digest: 'fresh-1' }, { origin, idb: idb4, desktop: null });
    assert.equal(okSaved, true);
    assert.equal(ls4.getItem('noise.web.guest.v1'), null, 'no plaintext guest token written to localStorage');
    assert.deepEqual(await rememberedGuest({ origin, idb: idb4, desktop: null }), { token: token2, pin, digest: 'fresh-1' });

    const failSaved = await rememberJoinedGuest({ token: token1, pin, digest: 'fresh-2' }, { origin, idb: brokenIdb, desktop: null });
    assert.equal(failSaved, false);
    assert.equal(ls4.getItem('noise.web.guest.v1'), null, 'storage failure never falls back to writing new plaintext localStorage');
    // In-memory fallback still preserves current tab retry/access.
    assert.deepEqual(await rememberedGuest({ origin, idb: brokenIdb, desktop: null }), { token: token1, pin, digest: 'fresh-2' });
    await forgetGuest(null, { idb: idb4 });

    // 5. Pending joins migrate from legacy localStorage into protected IDB and never lock out on failure.
    const ls5 = makeFakeLocalStorage();
    globalThis.localStorage = ls5;
    const idb5 = makeFakeIdb();
    const inviteCode = 'A'.repeat(43);
    const digest = Array.from(
      new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(inviteCode))),
      (b) => b.toString(16).padStart(2, '0'),
    ).join('');
    const slotKey = 'noise.web.join.v1.' + pin + '.' + digest;
    ls5.setItem(slotKey, JSON.stringify({ token: token2, pin, digest }));
    assert.equal(await hasPendingJoin({ pin, invite: inviteCode }, { origin, idb: idb5 }), true);
    assert.equal(ls5.getItem(slotKey), null, 'legacy pending join migrated out of localStorage');
    assert.deepEqual(await loadProtectedPendingJoin(pin, digest, { origin, idb: idb5 }), {
      status: 'valid',
      identity: { token: token2, pin, digest },
    });
    // Saving a new protected pending join directly and forgetting via rememberJoinedGuest clears it.
    await saveProtectedPendingJoin({ token: token2, pin, digest, origin, idb: idb5 });
    await rememberJoinedGuest({ token: token2, pin, digest }, { origin, idb: idb5, desktop: null });
    assert.equal((await loadProtectedPendingJoin(pin, digest, { origin, idb: idb5 })).status, 'none');
    await forgetGuest(null, { idb: idb5 });

    // 6. Active session guard: stale legacy guest with different token or pin NEVER overwrites Windows DPAPI
    //    or seals into IndexedDB; matching active token migrates cleanly.
    const otherPin = 'b'.repeat(64);
    const activeTok = 'ActiveRegisteredTok_' + 'r'.repeat(30);
    const ls6 = makeFakeLocalStorage();
    globalThis.localStorage = ls6;
    const idb6 = makeFakeIdb();
    const dpapiCalls = [];
    const mockDesktop = { saveSession: async (s) => { dpapiCalls.push(s); } };
    // Seed both a stale legacy localStorage guest (different token & pin) AND a stale protected IDB guest.
    await saveProtectedGuest({ token: token1, pin, digest: 'stale-idb', origin, idb: idb6 });
    ls6.setItem('noise.web.guest.v1', JSON.stringify({ token: token2, pin: otherPin, digest: 'stale-ls' }));
    const resMismatch = await migrateLegacyGuest({
      activeToken: activeTok,
      activePin: pin,
      alreadyProtectedToken: activeTok,
      discardOtherProtected: true,
      origin,
      idb: idb6,
      desktop: mockDesktop,
    });
    assert.equal(resMismatch.discarded, true);
    assert.equal(resMismatch.migrated, false);
    assert.deepEqual(dpapiCalls, [], 'must never call desktop.saveSession for a mismatched stale legacy guest');
    assert.equal(ls6.getItem('noise.web.guest.v1'), null, 'stale legacy guest discarded from localStorage');
    assert.equal((await loadProtectedGuest({ origin, idb: idb6 })).status, 'none', 'stale protected IDB guest discarded for active session');

    // Same token as active session, same pin -> migrates cleanly; alreadyProtectedToken avoids redundant desktop.saveSession.
    ls6.setItem('noise.web.guest.v1', JSON.stringify({ token: token1, pin, digest: 'same-active' }));
    const resMatch = await migrateLegacyGuest({
      activeToken: token1,
      activePin: pin,
      alreadyProtectedToken: token1,
      discardOtherProtected: true,
      origin,
      idb: idb6,
      desktop: mockDesktop,
    });
    assert.equal(resMatch.migrated, true);
    assert.equal(resMatch.protectedSaved, true);
    assert.deepEqual(dpapiCalls, [], 'alreadyProtectedToken skips redundant desktop.saveSession');
    assert.equal(ls6.getItem('noise.web.guest.v1'), null);
    assert.deepEqual(await loadProtectedGuest({ origin, idb: idb6 }), {
      status: 'valid',
      identity: { token: token1, pin, digest: 'same-active' },
    });

    // Same token as active session but mismatched pin -> discarded without overwriting DPAPI or IDB.
    ls6.setItem('noise.web.guest.v1', JSON.stringify({ token: token1, pin: otherPin, digest: 'bad-pin' }));
    const resBadPin = await migrateLegacyGuest({
      activeToken: token1,
      activePin: pin,
      alreadyProtectedToken: token1,
      origin,
      idb: idb6,
      desktop: mockDesktop,
    });
    assert.equal(resBadPin.discarded, true);
    assert.deepEqual(dpapiCalls, []);
    assert.equal(ls6.getItem('noise.web.guest.v1'), null);

    // 7. Mismatched expectedPin/expectedDigest leaves legitimate guest untouched and returns null.
    await forgetGuest(null, { idb: idb6 });
    ls6.setItem('noise.web.guest.v1', JSON.stringify({ token: token1, pin, digest: 'legit-guest' }));
    assert.equal(
      await rememberedGuest({ expectedPin: otherPin, origin, idb: idb6, desktop: mockDesktop }),
      null,
      'mismatched expectedPin must not restore or migrate guest',
    );
    assert.ok(ls6.getItem('noise.web.guest.v1'), 'legitimate guest preserved when another pin is checked');
    assert.deepEqual(dpapiCalls, [], 'mismatched expectedPin must not call desktop.saveSession');
    assert.equal((await loadProtectedGuest({ origin, idb: idb6 })).status, 'none');
    assert.equal(
      await rememberedGuest({ expectedPin: pin, expectedDigest: 'other-digest', origin, idb: idb6, desktop: mockDesktop }),
      null,
      'mismatched expectedDigest must not migrate guest',
    );
    assert.deepEqual(dpapiCalls, []);
    // Normal check with matching pin succeeds and preserves access.
    assert.deepEqual(
      await rememberedGuest({ expectedPin: pin, origin, idb: idb6, desktop: null }),
      { token: token1, pin, digest: 'legit-guest' },
    );
    await forgetGuest(null, { idb: idb6 });

    // 8. Pending join edge cases: mismatched pin does not touch valid slot, leftover plaintext cleans up on IDB hit,
    //    and broken IDB preserves legacy pending join without locking user out.
    const ls8 = makeFakeLocalStorage();
    globalThis.localStorage = ls8;
    const idb8 = makeFakeIdb();
    const invite2 = 'B'.repeat(43);
    const digest2 = Array.from(
      new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(invite2))),
      (b) => b.toString(16).padStart(2, '0'),
    ).join('');
    const slot2 = 'noise.web.join.v1.' + pin + '.' + digest2;
    await saveProtectedPendingJoin({ token: token2, pin, digest: digest2, origin, idb: idb8 });
    ls8.setItem(slot2, JSON.stringify({ token: token2, pin, digest: digest2 }));
    assert.equal(await hasPendingJoin({ pin: otherPin, invite: invite2 }, { origin, idb: idb8 }), false);
    assert.ok(ls8.getItem(slot2), 'mismatched pin check does not touch another pin pending slot');
    assert.equal(await hasPendingJoin({ pin, invite: invite2 }, { origin, idb: idb8 }), true);
    assert.equal(ls8.getItem(slot2), null, 'matching IDB pending join cleans up leftover plaintext copy');

    // Broken IDB preserves legacy pending join and still reports it available.
    const invite3 = 'C'.repeat(43);
    const digest3 = Array.from(
      new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(invite3))),
      (b) => b.toString(16).padStart(2, '0'),
    ).join('');
    const slot3 = 'noise.web.join.v1.' + pin + '.' + digest3;
    ls8.setItem(slot3, JSON.stringify({ token: token1, pin, digest: digest3 }));
    assert.equal(await hasPendingJoin({ pin, invite: invite3 }, { origin, idb: brokenIdb }), true);
    assert.ok(ls8.getItem(slot3), 'legacy pending join preserved when protected storage fails');
    await forgetGuest(null, { idb: idb8 });
  } finally {
    globalThis.localStorage = prevStorage;
  }
});
