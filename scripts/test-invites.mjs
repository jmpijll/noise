// Unit tests for the invite page's pure parts (src/browser/invites.mjs):
// classifying a preview answer, bounding the host's fields, and the copy of
// every state with and without the extended preview (UX work package 11).
// The page itself is covered by scripts/browser/invites.mjs in headless Chromium.
//
//   node --test --test-isolation=none scripts/test-invites.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { classifyPreview, normalizePreview, inviteView, serverInitials, INVITE_STATES } from '../src/browser/invites.mjs';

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
  assert.deepEqual(p.counts, { online: 5, members: 9, liveStreams: 1 });
  assert.equal(p.version, '1.4.4');
  const bad = normalizePreview({
    status: 'valid', expires_at: 1.5, remaining_uses: -1, max_uses: 0,
    server: { name: 'x'.repeat(41) }, inviter: { display_name: 'Ma\nra', portrait: 9, avatar_rgba: 'AAAA' },
    counts: { online: -2, members: '9', live_streams: null }, version: '<b>1</b>', grants_owner: 'yes',
  });
  assert.deepEqual(bad, {
    expiresAt: null, remainingUses: null, maxUses: null, serverName: null, inviter: null,
    counts: null, version: null, grantsOwner: false,
  });
  const avatar = 'A'.repeat(5464);
  assert.equal(normalizePreview({ inviter: { display_name: 'Mara', avatar_rgba: avatar } }).inviter.avatar, avatar);
  assert.equal(normalizePreview({ inviter: { display_name: 'Mara', avatar_rgba: avatar + 'A' } }).inviter.avatar, null);
});

test('the valid card with the extended preview reads as the mockup', () => {
  const v = view(ok(full));
  assert.equal(v.mark, 'AH');
  assert.equal(v.title, 'After Hours');
  assert.equal(v.by, 'Mara invited you to join');
  assert.deepEqual(v.stats, [{ tone: 'online', text: '5 online' }, { tone: 'members', text: '9 members' }, { tone: 'live', text: '1 stream live' }]);
  assert.equal(v.help, 'Shown to people in After Hours. Change it any time.');
  assert.equal(v.signIn, 'Sign in to After Hours');
  assert.equal(v.button, 'Join as a guest');
  assert.equal(v.saved, 'Your guest identity is saved in this browser. Set a password later to use it on other devices.');
  assert.equal(v.form, true);
  assert.equal(v.notice, null);
  assert.deepEqual(v.trust, {
    mark: 'ok', text: 'Server key matches this invite',
    host: 'afterhours.example · Noise 1.4.4 · key 209c…7752', terms: 'invite expires in 6 days · 4 uses left',
  });
  assert.deepEqual(view(ok({ ...full, counts: { online: 1, members: 1, live_streams: 0 } })).stats.map((s) => s.text), ['1 online', '1 member']);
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
  assert.deepEqual(v.stats, []);
  assert.equal(v.help, 'Shown to people in this server. Change it any time.');
  assert.equal(v.signIn, 'Sign in to this server');
  assert.deepEqual(v.trust, { mark: 'ok', text: 'Server key matches this invite', host: 'afterhours.example · key 209c…7752', terms: 'invite expires in 6 days · 4 uses left' });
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
    assert.deepEqual(v.stats, [], state + ' shows no presence');
    assert.equal(v.trust.terms, '', state + ' shows no terms');
  }
});

test('trust label: what was verified and how', () => {
  assert.deepEqual(view({ state: 'loading' }).trust, { mark: 'pending', text: 'Checking the server key…', host: 'afterhours.example · key 209c…7752', terms: '' });
  assert.deepEqual(view({ state: 'mismatch' }).trust, { mark: 'bad', text: 'Server key doesn’t match this invite', host: 'afterhours.example · expected key 209c…7752', terms: '' });
  assert.deepEqual(view({ state: 'unreachable', reason: 'network' }).trust, { mark: null, text: '', host: 'afterhours.example · key 209c…7752', terms: '' });
  // A malformed link: the host was never asked, nothing is claimed.
  const malformed = inviteView({ state: 'unknown' }, { host, pin: null, now });
  assert.deepEqual(malformed.trust, { mark: null, text: '', host: 'afterhours.example', terms: '' });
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
