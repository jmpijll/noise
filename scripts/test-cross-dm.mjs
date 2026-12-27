// Unit tests for linked direct messages across servers (src/browser/cross-dm.mjs,
// W113 A and W114 A), against two synthetic servers.
//
// Each fake host checks real Ed25519 signatures over the byte layouts in
// src/cross_dm.rs (binding_signing_bytes, route_signing_bytes, derive_pair_id),
// and the fake Windows signer follows the app's server-page signer bridge
// (home-only route signing). Nothing here connects anywhere.
//
//   node --test --test-isolation=none scripts/test-cross-dm.mjs

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createHash, generateKeyPairSync, sign, verify, createPublicKey } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { shortNoiseId, shortPin, parseRoute, checkRoute, checkProposal, dmView, homeDigest, createCrossDm } from '../src/browser/cross-dm.mjs';

// ------------------------------------------------------------ crypto
const b64 = (buf) => Buffer.from(buf).toString('base64url');
const unb64 = (s) => Buffer.from(s, 'base64url');
const hex = (buf) => Buffer.from(buf).toString('hex');
const sha = (...parts) => createHash('sha256').update(Buffer.concat(parts.map((p) => Buffer.from(p)))).digest();
const i64 = (n) => { const b = Buffer.alloc(8); b.writeBigInt64BE(BigInt(n)); return b; };
const u32 = (n) => { const b = Buffer.alloc(4); b.writeUInt32BE(n); return b; };
const fingerprint = (pub) => hex(sha('noise/identity-key/v1\0', pub));
function pair(a, b) {
  const [lo, hi] = Buffer.compare(a, b) < 0 ? [a, b] : [b, a];
  return { pairId: hex(sha('noise/dm-pair/v1\0', lo, hi)), lo, hi };
}
const bindBytes = (pin, origin, memberId, pub, challenge, issuedAt) =>
  Buffer.concat([Buffer.from('noise/identity-bind/v2\0'), Buffer.from(pin, 'hex'), u32(Buffer.byteLength(origin)), Buffer.from(origin), i64(memberId), pub, challenge, i64(issuedAt)]);
const routeBytes = (pairId, pin, channelId, epoch) =>
  Buffer.concat([Buffer.from('noise/dm-route/v1\0'), Buffer.from(pairId, 'hex'), Buffer.from(pin, 'hex'), i64(channelId), i64(epoch)]);
function person() {
  const { privateKey, publicKey } = generateKeyPairSync('ed25519');
  const pub = publicKey.export({ format: 'der', type: 'spki' }).subarray(-32);
  return { privateKey, pub, key: b64(pub), fp: fingerprint(pub), sign: (bytes) => b64(sign(null, bytes, privateKey)) };
}
const keyObject = (pub) => createPublicKey({ key: Buffer.concat([Buffer.from('302a300506032b6570032100', 'hex'), pub]), format: 'der', type: 'spki' });
const verifies = (pub, bytes, sig) => { try { return verify(null, bytes, keyObject(pub), unb64(sig)); } catch { return false; } };

// ------------------------------------------------------------ a fake host
class HostError extends Error {}
function fakeHost({ origin, pin, me, peer, channel }) {
  const h = { origin, pin, me, peer, channel, ids: new Map(), challenges: new Set(), route: null, proposal: null, lastEpoch: 0, calls: [], exchanged: true };
  const fail = (code) => { throw new HostError(code); };
  // DmRouteStatus, field for field (src/cross_dm.rs).
  const status = () => ({ channel_id: channel, reciprocal_contact: h.exchanged, role: h.route ? (h.route.canonical_server_pin === pin ? 'canonical' : 'redirect') : 'local', active_route: h.route, last_epoch: h.lastEpoch, pending_proposal: h.proposal, deduplicated: false });
  const pairNow = () => (h.ids.get(me) && h.ids.get(peer)) ? pair(unb64(h.ids.get(me).public_key), unb64(h.ids.get(peer).public_key)) : null;
  const clear = () => { h.route = null; h.proposal = null; };
  h.as = (actor) => async (cmd) => {
    h.calls.push({ actor, ...cmd });
    const other = actor === me ? peer : me;
    switch (cmd.op) {
      case 'identity_status': return { bound: h.ids.has(actor), server_pin: pin, member_id: actor, identity: h.ids.get(actor) || null };
      case 'list_routes': return { routes: h.route || h.proposal || h.lastEpoch ? [status()] : [] };
      case 'get_route': if (cmd.channel_id !== channel) fail('not_found'); return status();
      case 'peer_identity':
        if (cmd.channel_id !== channel) fail('not_found');
        // Before both have messaged: the same reply whether or not the peer linked.
        if (!h.exchanged) return { channel_id: channel, peer_id: other, server_pin: pin, reciprocal_contact: false, identity: null, pair_id: null };
        return { channel_id: channel, peer_id: other, server_pin: pin, reciprocal_contact: true, identity: h.ids.get(other) || null, pair_id: pairNow()?.pairId || null };
      case 'identity_challenge': { const c = b64(sha('challenge', String(Math.random()))); h.challenges.add(c); return { challenge: c, server_pin: pin, origin, member_id: actor, created_at: 1, expires_at: 4102444800 }; }
      case 'bind_identity': {
        if (!h.challenges.delete(cmd.challenge)) fail('invalid_input:challenge');
        if (cmd.origin !== origin) fail('invalid_input:origin');
        const pub = unb64(cmd.public_key);
        if (!verifies(pub, bindBytes(pin, origin, actor, pub, unb64(cmd.challenge), cmd.issued_at), cmd.signature)) fail('invalid_input:signature');
        if (h.ids.has(actor) && h.ids.get(actor).public_key !== cmd.public_key && !cmd.replace) fail('conflict:identity_already_bound');
        if (h.ids.has(actor) && h.ids.get(actor).public_key !== cmd.public_key) clear();
        const proof = { public_key: cmd.public_key, fingerprint: fingerprint(pub), server_pin: pin, origin, member_id: actor, challenge: cmd.challenge, issued_at: cmd.issued_at, signature: cmd.signature };
        h.ids.set(actor, proof);
        return proof;
      }
      case 'unbind_identity': { const had = h.ids.delete(actor); clear(); return { unbound: had }; }
      case 'propose_route': {
        if (!h.exchanged) fail('conflict:reciprocal_contact_required');
        if (cmd.canonical_server_pin !== pin || cmd.canonical_channel_id !== cmd.channel_id) fail('conflict:proposal_must_be_on_home');
        const p = pairNow(); if (!p) fail('conflict:peer_identity_required');
        if (cmd.epoch <= h.lastEpoch) fail('conflict:stale_route_epoch');
        const pub = unb64(h.ids.get(actor).public_key);
        if (!verifies(pub, routeBytes(p.pairId, pin, channel, cmd.epoch), cmd.signature)) fail('invalid_input:signature');
        h.proposal = { channel_id: channel, pair_id: p.pairId, proposer_member_id: actor, proposer_public_key: h.ids.get(actor).public_key, canonical_server_pin: pin, canonical_channel_id: channel, epoch: cmd.epoch, proposer_signature: cmd.signature, created_at: 1, expires_at: 2 };
        return h.proposal;
      }
      case 'accept_route': {
        const q = h.proposal; if (!q) fail('not_found');
        if (q.proposer_member_id === actor) fail('conflict:cannot_self_accept');
        const p = pairNow();
        const mine = unb64(h.ids.get(actor).public_key);
        if (!verifies(mine, routeBytes(p.pairId, pin, channel, q.epoch), cmd.signature)) fail('invalid_input:signature');
        const proposerLo = q.proposer_public_key === b64(p.lo);
        h.route = { pair_id: p.pairId, key_lo: b64(p.lo), key_hi: b64(p.hi), canonical_server_pin: pin, canonical_channel_id: channel, epoch: q.epoch, sig_lo: proposerLo ? q.proposer_signature : cmd.signature, sig_hi: proposerLo ? cmd.signature : q.proposer_signature };
        h.lastEpoch = q.epoch; h.proposal = null;
        return status();
      }
      case 'decline_route': { const had = !!h.proposal; h.proposal = null; return { channel_id: channel, declined: had }; }
      case 'apply_route': {
        const r = cmd.route, p = pairNow();
        if (!p || r.pair_id !== p.pairId) fail('conflict:identity_mismatch');
        if (!verifies(p.lo, routeBytes(r.pair_id, r.canonical_server_pin, r.canonical_channel_id, r.epoch), r.sig_lo)
          || !verifies(p.hi, routeBytes(r.pair_id, r.canonical_server_pin, r.canonical_channel_id, r.epoch), r.sig_hi)) fail('invalid_input:signature');
        if (r.epoch <= h.lastEpoch) fail('conflict:stale_route_epoch');
        if (r.canonical_server_pin === pin && r.canonical_channel_id !== channel) fail('conflict:canonical_channel_mismatch');
        h.route = r; h.lastEpoch = r.epoch; h.proposal = null;
        return status();
      }
      case 'clear_route': clear(); return status();
      default: fail('unknown_op');
    }
  };
  return h;
}

// The Windows signer for one person (dm-signer.md): home-only route signing,
// per-origin opt-in, key-wide anti-equivocation routeEpochs, and the person
// always answers Yes unless `answer: false`.
function fakeSigner(who, page, { answer = true, defer = true, routeEpochs = new Map() } = {}) {
  const bound = new Map(); // origin → memberId
  const signed = [];
  let staged = null;
  return {
    ...(defer ? { async commitIdentityBinding(proof) {
      if (!staged || proof.public_key !== who.key || proof.member_id !== staged) throw new Error('Nothing to commit');
      bound.set(page.origin, staged); staged = null; signed.push('commit'); return true;
    } } : {}),
    signed,
    routeEpochs,
    async getIdentityStatus({ memberId }) {
      const o = page.origin;
      return bound.get(o) === memberId ? { available: true, bound: true, origin: o, serverPin: page.pin, memberId, publicKey: who.key, fingerprint: who.fp } : { available: true, bound: false, origin: o };
    },
    bound,
    async signIdentityBind(req) {
      if (!answer) throw new Error('Cancelled');
      if (bound.has(page.origin) && bound.get(page.origin) !== req.memberId && req.replace !== true) throw new Error('Wrong account for this server\'s Noise ID binding.');
      if (req.serverPin !== page.pin) throw new Error('Server pin mismatch');
      if (req.origin && req.origin !== page.origin) throw new Error('Origin mismatch');
      const issuedAt = 1766270005;
      const signature = who.sign(bindBytes(page.pin, page.origin, req.memberId, who.pub, unb64(req.challenge), issuedAt));
      if (req.deferCommit) staged = req.memberId; else bound.set(page.origin, req.memberId);
      signed.push('bind');
      return { publicKey: who.key, fingerprint: who.fp, serverPin: page.pin, origin: page.origin, memberId: req.memberId, challenge: req.challenge, issuedAt, signature };
    },
    async signDmRoute(req) {
      if (!answer) throw new Error('Cancelled');
      if (bound.get(page.origin) !== req.memberId) throw new Error('Noise ID is not linked to this server.');
      if (req.canonicalServerPin !== page.pin) throw new Error('DM home must be this server.');
      if (!Number.isSafeInteger(req.canonicalChannelId) || req.canonicalChannelId < 1) throw new Error('Invalid canonical channel');
      if (!Number.isSafeInteger(req.epoch) || req.epoch < 1) throw new Error('Invalid epoch');
      const { pairId } = pair(who.pub, unb64(req.peerPublicKey));
      if (pairId !== req.pairId) throw new Error('Pair ID mismatch');
      if (fingerprint(unb64(req.peerPublicKey)) !== req.peerFingerprint) throw new Error('Peer fingerprint mismatch');
      const prev = routeEpochs.get(pairId);
      let effectiveEpoch = req.epoch;
      if (prev) {
        const sameTarget = prev.pin === req.canonicalServerPin && prev.channel === req.canonicalChannelId;
        if (req.action === 'accept') {
          if (req.epoch < prev.maxEpoch || (req.epoch === prev.maxEpoch && !sameTarget)) throw new Error('Route epoch already signed');
        } else if (req.action === 'propose') {
          if (!(req.epoch > prev.maxEpoch || (req.epoch === prev.maxEpoch && sameTarget))) {
            if (prev.maxEpoch >= Number.MAX_SAFE_INTEGER) throw new Error('Route epoch overflow');
            effectiveEpoch = Math.max(req.epoch, prev.maxEpoch + 1);
          }
        }
      }
      if (req.action === 'accept' && !verifies(unb64(req.peerPublicKey), routeBytes(pairId, req.canonicalServerPin, req.canonicalChannelId, effectiveEpoch), req.proposerSignature)) throw new Error('Invalid proposer signature');
      routeEpochs.set(pairId, { pin: req.canonicalServerPin, channel: req.canonicalChannelId, maxEpoch: effectiveEpoch });
      signed.push(req.action);
      return { action: req.action, pairId, publicKey: who.key, fingerprint: who.fp, canonicalServerPin: req.canonicalServerPin, canonicalChannelId: req.canonicalChannelId, epoch: effectiveEpoch, signature: who.sign(routeBytes(pairId, req.canonicalServerPin, req.canonicalChannelId, effectiveEpoch)) };
    },
    async clearIdentityBinding() { bound.delete(page.origin); return true; },
  };
}

// ------------------------------------------------------------ a tiny DOM
class FakeNode {
  constructor(tag) { this.tagName = tag.toUpperCase(); this.children = []; this.dataset = {}; this.attrs = {}; this.hidden = false; this.disabled = false; this._text = ''; this.listeners = {}; this.value = ''; this.className = ''; this.isConnected = true; }
  append(...n) { this.children.push(...n.map((x) => typeof x === 'string' ? Object.assign(new FakeNode('#text'), { _text: x }) : x)); }
  replaceChildren(...n) { this.children = []; this.append(...n); }
  setAttribute(k, v) { this.attrs[k] = String(v); }
  getAttribute(k) { return this.attrs[k] ?? null; }
  removeAttribute(k) { delete this.attrs[k]; }
  focus() { FakeNode.focused = this; }
  addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); }
  get textContent() { return this._text + this.children.map((c) => c.textContent).join(''); }
  set textContent(v) { this._text = String(v); this.children = []; }
  showModal() { this.open = true; }
  close() { this.open = false; const l = this.listeners.close || []; this.listeners.close = []; for (const f of l) f(); }
  all() { return [this, ...this.children.flatMap((c) => c.all())]; }
  contains(n) { return this.all().includes(n); }
  querySelectorAll(sel) { const tags = sel.split(',').map((t) => t.trim().toUpperCase()); return this.all().filter((n) => n !== this && tags.includes(n.tagName)); }
}
function dom() {
  const byId = new Map();
  for (const id of ['dm-route', 'noise-id-card']) byId.set(id, Object.assign(new FakeNode('div'), { id, hidden: true }));
  const body = new FakeNode('body');
  body.append = (...n) => { for (const x of n) if (x.id) byId.set(x.id, x); };
  FakeNode.focused = null;
  globalThis.document = { createElement: (t) => new FakeNode(t), createTextNode: (t) => Object.assign(new FakeNode('#text'), { _text: t }), body, get activeElement() { return FakeNode.focused?.isConnected === false ? body : FakeNode.focused || body; } };
  globalThis.Option = class extends FakeNode { constructor(text, value) { super('option'); this._text = text; this.value = value; } };
  return { $: (id) => byId.get(id) || null, element: (tag, text, cls) => Object.assign(new FakeNode(tag), { _text: text ?? '', className: cls || '' }) };
}
const buttons = (root) => root.all().filter((n) => n.tagName === 'BUTTON');
const press = async (root, label) => {
  const b = buttons(root).find((n) => n.textContent === label);
  assert.ok(b, 'no button “' + label + '” in: ' + buttons(root).map((n) => n.textContent).join(', '));
  await b.onclick();
  await settle();
};
const settle = () => new Promise((r) => setTimeout(r, 5));

// One page: a person on one server, in the browser or in Noise for Windows.
function page(host, who, { mac = null, guest = false, signer = null, servers = [], answers = [], dms = null, failing = null } = {}) {
  const store = new Map();
  globalThis.localStorage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, String(v)) };
  const clipboard = [];
  Object.defineProperty(globalThis, 'navigator', { value: { clipboard: { writeText: async (t) => { clipboard.push(t); } } }, configurable: true });
  const opened = [];
  globalThis.window = { __noiseDesktop: signer || undefined, NoiseShell: { otherServers: () => servers, openServerInbox: (o, at) => opened.push([o, at]) } };
  if (mac) window.noiseMac = { features: mac, request() { throw Error('Use the shared signer'); } };
  globalThis.location = { origin: host.origin };
  const { $, element } = dom();
  const said = [];
  let changes = 0, selected = null, inbox = 0, cards = 0;
  const dm = { channel_id: host.channel, isDm: true, name: 'Pat', peer_id: host.peer === who ? host.me : host.peer };
  const composer = Object.assign(new FakeNode('textarea'), { id: 'message' });
  const call = host.as(who);
  const x = createCrossDm({
    $, element, host: (cmd) => failing?.has(cmd.op) ? Promise.reject(new Error(failing.get?.(cmd.op) || 'offline')) : call(cmd), restFocus: () => composer, me: () => ({ member_id: who, display_name: 'Sam', username: guest ? null : 'sam' }), features: () => ['cross_server_dms'],
    serverName: () => host.name || 'Alpha', status: (t) => said.push(t), changed: () => changes++, locked: () => false,
    select: (id) => { if (id !== host.channel) return false; selected = id; return true; }, openInbox: () => inbox++,
    dmWith: (memberId) => (dms || [dm]).find((d) => d.peer_id === memberId) || null, profileChanged: () => cards++,
  });
  // Dialog answers, in order (a pasted route, or true to confirm).
  const realAsk = $;
  void realAsk;
  return { x, $, dm, said, composer, clipboard, opened, store, get changes() { return changes; }, get selected() { return selected; }, get inbox() { return inbox; }, get cards() { return cards; },
    question() { const d = $('dm-route-dialog'); return d?.open ? d.textContent : null; },
    async answer(value) {
      await settle();
      const d = $('dm-route-dialog');
      assert.ok(d?.open, 'a question is open');
      const field = d.all().find((n) => n.tagName === 'TEXTAREA');
      if (field && typeof value === 'string') field.value = value;
      const label = value === false ? 'Cancel' : buttons(d).at(-1).textContent;
      await buttons(d).find((n) => n.textContent === label).onclick();
      await settle();
    },
  };
}

// Two servers, Alpha and Bravo; Sam (member 2 on Alpha, 7 on Bravo) and Pat
// (member 3 on Alpha, 9 on Bravo) have a DM on each (10 on Alpha, 42 on Bravo).
function world() {
  const sam = person(), pat = person();
  const alpha = Object.assign(fakeHost({ origin: 'https://alpha.example', pin: 'a'.repeat(64), me: 2, peer: 3, channel: 10 }), { name: 'Alpha' });
  const bravo = Object.assign(fakeHost({ origin: 'https://bravo.example', pin: 'b'.repeat(64), me: 7, peer: 9, channel: 42 }), { name: 'Bravo' });
  return { sam, pat, alpha, bravo };
}
// Pat links and acts on a host directly (their own device, elsewhere).
async function patLinks(host, pat) {
  const call = host.as(host.peer);
  const ch = await call({ op: 'identity_challenge' });
  return call({ op: 'bind_identity', public_key: pat.key, origin: host.origin, challenge: ch.challenge, issued_at: 5, signature: pat.sign(bindBytes(host.pin, host.origin, host.peer, pat.pub, unb64(ch.challenge), 5)), replace: false });
}
async function patAccepts(host, pat) {
  const q = host.proposal;
  return host.as(host.peer)({ op: 'accept_route', channel_id: host.channel, signature: pat.sign(routeBytes(q.pair_id, q.canonical_server_pin, q.canonical_channel_id, q.epoch)) });
}
async function patProposes(host, pat, epoch = host.lastEpoch + 1) {
  const p = pair(pat.pub, unb64(host.ids.get(host.me).public_key));
  return host.as(host.peer)({ op: 'propose_route', channel_id: host.channel, canonical_server_pin: host.pin, canonical_channel_id: host.channel, epoch, signature: pat.sign(routeBytes(p.pairId, host.pin, host.channel, epoch)) });
}

// ------------------------------------------------------------ pure parts
test('short Noise ID: the first 12 hex digits, upper case, in three groups', () => {
  const fp = '0123456789abcdef' + '0'.repeat(48);
  assert.equal(shortNoiseId(fp), '0123 4567 89AB', 'the Windows short_fingerprint form');
  assert.match(shortNoiseId(person().fp), /^[0-9A-F]{4} [0-9A-F]{4} [0-9A-F]{4}$/);
  assert.equal(shortNoiseId('not hex'), '');
  assert.equal(shortNoiseId('F'.repeat(64)), '', 'upper-case hex is not the host’s form');
  assert.equal(shortPin('c'.repeat(64)), 'cccc cccc … cccc');
});

test('a pasted route must be exactly the co-signed token', () => {
  const route = { pair_id: 'd'.repeat(64), key_lo: 'A'.repeat(43), key_hi: 'B'.repeat(43), canonical_server_pin: 'a'.repeat(64), canonical_channel_id: 10, epoch: 1, sig_lo: 'C'.repeat(86), sig_hi: 'D'.repeat(86) };
  assert.deepEqual(parseRoute(JSON.stringify(route)).route, route);
  assert.deepEqual(parseRoute(JSON.stringify({ route })).route, route, 'the apply_route envelope is accepted');
  assert.ok(parseRoute('{').error);
  assert.ok(parseRoute('[]').error);
  assert.ok(parseRoute(JSON.stringify({ ...route, url: 'https://evil.example/' })).error, 'no extra fields, such as an address');
  assert.ok(parseRoute(JSON.stringify({ ...route, canonical_channel_id: 0 })).error);
  assert.ok(parseRoute(JSON.stringify({ ...route, canonical_channel_id: '10' })).error);
  assert.ok(parseRoute(JSON.stringify({ ...route, key_hi: route.key_lo })).error);
  assert.ok(parseRoute(JSON.stringify({ ...route, canonical_server_pin: 'A'.repeat(64) })).error);
  const ctx = { pairId: 'd'.repeat(64), ownPin: 'b'.repeat(64), channelId: 42, lastEpoch: 0 };
  assert.equal(checkRoute(route, ctx), null);
  assert.match(checkRoute(route, { ...ctx, pairId: null }), /Noise ID/);
  assert.match(checkRoute(route, { ...ctx, pairId: 'e'.repeat(64) }), /different conversation/);
  assert.match(checkRoute(route, { ...ctx, lastEpoch: 1 }), /already/);
  assert.match(checkRoute(route, { ...ctx, ownPin: 'a'.repeat(64) }), /another conversation on this server/);
  assert.equal(checkRoute(route, { ...ctx, ownPin: 'a'.repeat(64), channelId: 10 }), null, 'the home itself may take its own route');
});

test('agreeing checks the suggestion names this conversation and the peer’s key', () => {
  const p = { proposer_member_id: 3, canonical_server_pin: 'a'.repeat(64), canonical_channel_id: 10, proposer_public_key: 'K'.repeat(43), pair_id: 'd'.repeat(64) };
  const ctx = { ownPin: 'a'.repeat(64), channelId: 10, peerKey: 'K'.repeat(43), pairId: 'd'.repeat(64), myId: 2 };
  assert.equal(checkProposal(p, ctx), null);
  assert.ok(checkProposal(p, { ...ctx, myId: 3 }));
  assert.ok(checkProposal(p, { ...ctx, channelId: 11 }));
  assert.ok(checkProposal(p, { ...ctx, ownPin: 'b'.repeat(64) }));
  assert.ok(checkProposal(p, { ...ctx, peerKey: 'L'.repeat(43) }));
  assert.ok(checkProposal(p, { ...ctx, pairId: null }));
  assert.ok(checkProposal(null, ctx));
});

test('every route state has one view', () => {
  const base = { supported: true, myId: 2, identity: { bound: true }, peer: { identity: {}, pair_id: 'x' } };
  assert.equal(dmView({ ...base, supported: false, route: {} }).kind, 'off');
  assert.equal(dmView({ ...base, route: null }).kind, 'off');
  assert.equal(dmView({ ...base, route: { role: 'local', last_epoch: 0 } }).kind, 'ready');
  assert.equal(dmView({ ...base, peer: { identity: null, pair_id: null }, route: { role: 'local', last_epoch: 0 } }).kind, 'none');
  assert.equal(dmView({ ...base, identity: { bound: false }, route: { role: 'local', last_epoch: 0 } }).kind, 'none');
  assert.equal(dmView({ ...base, route: { role: 'local', last_epoch: 2 } }).kind, 'stopped');
  assert.equal(dmView({ ...base, route: { role: 'local', last_epoch: 0, pending_proposal: { proposer_member_id: 2 } } }).kind, 'sent');
  assert.equal(dmView({ ...base, route: { role: 'local', last_epoch: 0, pending_proposal: { proposer_member_id: 3 } } }).kind, 'asked');
  assert.equal(dmView({ ...base, route: { role: 'canonical', active_route: {} } }).kind, 'home');
  assert.equal(dmView({ ...base, route: { role: 'redirect', active_route: {} } }).kind, 'earlier');
  assert.equal(dmView({ ...base, route: { role: 'redirect', active_route: null, last_epoch: 1 } }).kind, 'stopped', 'a redirect without a route is not read-only');
});

// ------------------------------------------------------------ two servers
test('Mac Noise ID uses the same deferred confirmation, signing and unlinking as Windows', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const signer = fakeSigner(sam, alpha);
  const browser = page(alpha, 2);
  await browser.x.load();
  assert.match(browser.$('noise-id-card').textContent, /Link in the Noise app/);
  for (const options of [{ mac: [] }, { mac: ['noiseId'], guest: true }]) {
    const earlier = page(alpha, 2, { signer, ...options });
    await earlier.x.load();
    assert.deepEqual(buttons(earlier.$('noise-id-card')), []);
    assert.doesNotMatch(earlier.$('noise-id-card').textContent, /Windows|PC|Back up|Restore/);
  }
  const mac = page(alpha, 2, { signer, mac: ['noiseId'] });
  await mac.x.load();
  assert.deepEqual(buttons(mac.$('noise-id-card')).map(b => b.textContent), ['Link Noise ID…']);
  await press(mac.$('noise-id-card'), 'Link Noise ID…');
  assert.deepEqual(signer.signed, ['bind', 'commit']);
  assert.equal(signer.bound.get(alpha.origin), 2);
  await mac.x.show(mac.dm);
  await press(mac.$('dm-route'), 'Make this home…');
  assert.equal(alpha.proposal.epoch, 1);
  const unlinking = press(mac.$('noise-id-card'), 'Unlink');
  await mac.answer(true);
  await unlinking;
  assert.equal(signer.bound.has(alpha.origin), false);
  assert.equal(alpha.ids.has(2), false);
});

test('two servers: link on both, agree on Alpha as home, copy the route to Bravo', async () => {
  const { sam, pat, alpha, bravo } = world();
  await patLinks(alpha, pat);
  await patLinks(bravo, pat);

  // Sam on Alpha, in Noise for Windows.
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  await a.x.load();
  assert.match(a.$('noise-id-card').textContent, /Link Noise ID…/);
  await press(a.$('noise-id-card'), 'Link Noise ID…');
  assert.equal(alpha.ids.get(2).fingerprint, sam.fp);
  assert.match(a.$('noise-id-card').textContent, new RegExp(shortNoiseId(sam.fp)));
  await press(a.$('noise-id-card'), 'Copy full ID');
  assert.equal(a.clipboard.at(-1), sam.fp, 'Copy full ID copies the 64-hex fingerprint');

  await a.x.show(a.dm);
  assert.equal(a.$('dm-route').hidden, false);
  assert.match(a.$('dm-route').textContent, /Choose one home conversation/);
  // The member card shows Pat's ID only because they share this DM.
  assert.match(a.x.memberSection(3).textContent, new RegExp(shortNoiseId(pat.fp)));
  assert.equal(a.x.memberSection(99), null);

  await press(a.$('dm-route'), 'Make this home…');
  assert.equal(alpha.proposal.epoch, 1);
  assert.equal(alpha.proposal.canonical_channel_id, 10);
  assert.match(a.$('dm-route').textContent, /Waiting for Pat/);

  await patAccepts(alpha, pat);
  a.x.event({ kind: 'dm_route', channel_id: 10 });
  await settle(); await settle();
  assert.match(a.$('dm-route').textContent, /Home conversation/);
  assert.equal(a.x.sendBlocked(a.dm), null, 'the home is writable');
  assert.equal(a.x.inboxContext(a.dm, 'Alpha'), 'Home · Alpha');
  await press(a.$('dm-route'), 'Copy route');
  const copied = a.clipboard.at(-1);
  assert.deepEqual(JSON.parse(copied), alpha.route);

  // Sam linked on Bravo from their PC earlier.
  const bPc = page(bravo, 7, { signer: fakeSigner(sam, bravo) });
  await bPc.x.load();
  await press(bPc.$('noise-id-card'), 'Link Noise ID…');
  const bravoCallsBefore = bravo.calls.length;
  // Sam on Bravo in a phone browser: no signer, but can paste the route.
  const b = page(bravo, 7, { servers: [{ origin: 'https://alpha.example', name: 'Alpha' }, { origin: 'https://other.example', name: 'Other' }] });
  await b.x.load();
  await b.x.show(b.dm);
  assert.match(b.$('dm-route').textContent, /needs the Noise app/);
  assert.equal(buttons(b.$('dm-route')).some((n) => n.textContent === 'Make this home…'), false, 'no signing without the signer');
  const pasting = press(b.$('dm-route'), 'Paste route…');
  await b.answer(copied);
  // Where it leads and whose agreement it is, before anything changes.
  assert.match(b.question(), /Continue on another server\?/);
  assert.match(b.question(), new RegExp(shortPin(alpha.pin)));
  assert.match(b.question(), new RegExp(shortNoiseId(sam.fp) + '.*' + shortNoiseId(pat.fp)));
  assert.equal(bravo.calls.filter((c) => c.op === 'apply_route').length, 0, 'nothing applied before the second answer');
  await b.answer(true);
  await pasting;
  assert.equal(bravo.route.canonical_server_pin, alpha.pin);
  assert.match(b.$('dm-route').textContent, /Earlier conversation/);
  assert.match(b.x.sendBlocked(b.dm), /home conversation/);
  assert.equal(b.x.inboxContext(b.dm, 'Bravo'), 'Earlier · read-only');
  assert.ok(bravo.calls.slice(bravoCallsBefore).every((c) => c.op !== 'propose_route' && c.op !== 'accept_route'), 'Bravo is never asked to sign anything');

  // Which server is home: only from this device's own list, and only on a click.
  assert.equal(b.opened.length, 0);
  const pick = b.$('dm-route').all().find((n) => n.tagName === 'SELECT');
  // Picking asks first, naming the key; cancelled, nothing is kept.
  const use = () => buttons(b.$('dm-route')).find((n) => n.textContent === 'Use server…');
  assert.equal(use().disabled, true, 'nothing chosen yet');
  // Arrow keys on a closed select commit each step: a change asks nothing.
  pick.value = 'https://other.example';
  pick.onchange();
  await settle();
  assert.equal(b.question(), null, 'a change alone opens no question');
  assert.equal(use().disabled, false);
  const picking = use().onclick(use());
  await settle();
  assert.match(b.question(), /Open Other as home\?/);
  assert.match(b.question(), new RegExp(shortPin(alpha.pin)));
  assert.equal(b.store.get('noise.dmHomes.v1'), undefined, 'not remembered before confirming');
  await b.answer(false);
  await picking;
  assert.equal(b.store.get('noise.dmHomes.v1'), undefined);
  assert.equal(b.opened.length, 0);
  // A wrong choice can be corrected: confirm Other, then Change server….
  pick.value = 'https://other.example';
  pick.onchange();
  const wrong = use().onclick(use());
  await b.answer(true);
  await wrong;
  assert.equal(b.x.inboxContext(b.dm, 'Bravo'), 'Earlier · continues on Other');
  assert.equal(b.opened.length, 1, 'confirming opens it, where the key is checked');
  await press(b.$('dm-route'), 'Change server…');
  assert.equal(b.x.inboxContext(b.dm, 'Bravo'), 'Earlier · read-only');
  const again = b.$('dm-route').all().find((n) => n.tagName === 'SELECT');
  assert.equal(document.activeElement, again, 'focus moves to the server choice');
  again.value = 'https://alpha.example';
  again.onchange();
  const right = use().onclick(use());
  await b.answer(true);
  await right;
  assert.equal(b.x.inboxContext(b.dm, 'Bravo'), 'Earlier · continues on Alpha');
  b.opened.length = 0;
  await press(b.$('dm-route'), 'Open home');
  const digest = await homeDigest(alpha.route);
  assert.deepEqual(b.opened, [['https://alpha.example', '#dm-home=' + alpha.pin + '.10.' + digest]]);
  assert.deepEqual(Object.keys(JSON.parse(b.store.get('noise.dmHomes.v1'))), [alpha.pin], 'only the pin → chosen origin is kept');

  // Arriving on Alpha with that address: shown only after Alpha confirms.
  const back = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  back.x.arrive(alpha.pin, 10, digest);
  await back.x.load();
  // load() does not wait for the arrival, which asks the host and hashes.
  for (let i = 0; i < 80 && back.selected === null; i++) await new Promise((done) => setTimeout(done, 25));
  assert.equal(back.selected, 10);
});

test('arriving with a wrong key or a conversation that is not home opens nothing', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  a.x.arrive('c'.repeat(64), 10, 'd'.repeat(64));
  await a.x.load();
  await settle();
  assert.equal(a.selected, null);
  assert.match(a.said.at(-1), /isn’t the home/);
  const b = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  b.x.arrive(alpha.pin, 10, 'd'.repeat(64));
  await b.x.load();
  await settle();
  assert.equal(b.selected, null, 'a local conversation is not a home');
  assert.equal(b.inbox, 1);
});

test('the home opens only for the agreement the earlier conversation named', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');
  await a.x.show(a.dm);
  await press(a.$('dm-route'), 'Make this home…');
  await patAccepts(alpha, pat);
  const first = await homeDigest(alpha.route);
  // They stop and agree again (epoch 2): the old address no longer opens it.
  await alpha.as(2)({ op: 'clear_route', channel_id: 10 });
  await patProposes(alpha, pat, 2);
  const s = fakeSigner(sam, alpha);
  const again = page(alpha, 2, { signer: s });
  await again.x.load(); await press(again.$('noise-id-card'), 'Confirm on this PC…');
  await again.x.show(again.dm);
  await press(again.$('dm-route'), 'Agree…');
  assert.equal(alpha.route.epoch, 2);
  const stale = page(alpha, 2);
  stale.x.arrive(alpha.pin, 10, first);
  // load starts an asynchronous route read and digest. Wait for navigation
  // to finish so a slow machine cannot make a rejected address pass early.
  async function resolve(page) {
    await page.x.load();
    const deadline = Date.now() + 2000;
    while (page.selected === null && !page.inbox && Date.now() < deadline) await settle();
  }
  await resolve(stale);
  assert.equal(stale.inbox, 1);
  assert.equal(stale.selected, null);
  const fresh = page(alpha, 2);
  fresh.x.arrive(alpha.pin, 10, await homeDigest(alpha.route));
  await resolve(fresh);
  assert.equal(fresh.selected, 10);
  // Malformed addresses are ignored outright.
  const bad = page(alpha, 2);
  bad.x.arrive(alpha.pin, 10, 'nope');
  await bad.x.load(); await settle();
  assert.equal(bad.selected, null);
  assert.equal(bad.inbox, 0);
});

test('no Noise ID or home until both have messaged (W118)', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  alpha.exchanged = false;
  // Not linked yourself: nothing at all.
  const web = page(alpha, 2);
  await web.x.load(); await web.x.show(web.dm);
  assert.equal(web.$('dm-route').hidden, true);
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');
  await a.x.show(a.dm);
  assert.match(a.$('dm-route').textContent, /Available once you’ve both messaged/);
  assert.deepEqual(buttons(a.$('dm-route')), [], 'nothing to choose yet');
  assert.equal(a.x.memberSection(3), null, 'no ID on the card');
  alpha.exchanged = true;
  a.x.event({ kind: 'dm_route', channel_id: 10 }); await settle(); await settle();
  assert.match(a.$('dm-route').textContent, /Choose one home conversation/);
});

test('a route for another pair, or an older one, is refused before it reaches the host', async () => {
  const { sam, pat, alpha, bravo } = world();
  const stranger = person();
  await patLinks(alpha, pat); await patLinks(bravo, pat);
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');
  const b = page(bravo, 7, { signer: fakeSigner(sam, bravo) });
  await b.x.load(); await press(b.$('noise-id-card'), 'Link Noise ID…');
  await b.x.show(b.dm);

  // A route between Pat and someone else, co-signed and otherwise valid.
  const p = pair(stranger.pub, pat.pub);
  const bytes = routeBytes(p.pairId, alpha.pin, 10, 1);
  const signer = (k) => (b64(stranger.pub) === b64(k) ? stranger : pat);
  const forged = { pair_id: p.pairId, key_lo: b64(p.lo), key_hi: b64(p.hi), canonical_server_pin: alpha.pin, canonical_channel_id: 10, epoch: 1, sig_lo: signer(p.lo).sign(bytes), sig_hi: signer(p.hi).sign(bytes) };
  const before = bravo.calls.length;
  const pasting = press(b.$('dm-route'), 'Paste route…');
  await b.answer(JSON.stringify(forged));
  await pasting;
  assert.equal(bravo.calls.slice(before).filter((c) => c.op === 'apply_route').length, 0);
  assert.match(b.said.at(-1), /different conversation/);
  assert.equal(bravo.route, null);

  // Damaged text: same.
  const again = press(b.$('dm-route'), 'Paste route…');
  await b.answer('{"pair_id": 1}');
  await again;
  assert.equal(bravo.calls.filter((c) => c.op === 'apply_route').length, 0);
});

test('Pat suggests Alpha; Sam agrees in Windows, or is told how on the web', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');
  await patProposes(alpha, pat);
  await a.x.show(a.dm);
  assert.match(a.$('dm-route').textContent, /Pat suggests continuing new messages here/);
  assert.equal(a.x.inboxContext(a.dm, 'Alpha'), 'Home suggested · Alpha');

  const web = page(alpha, 2);
  await web.x.load(); await web.x.show(web.dm);
  assert.match(web.$('dm-route').textContent, /Agreeing needs the Noise app/);
  assert.deepEqual(buttons(web.$('dm-route')).map((n) => n.textContent), ['Decline']);

  globalThis.window.__noiseDesktop = fakeSigner(sam, alpha);
  // The signer's own local record (linked above) is per signer: link again here.
  const win = page(alpha, 2, { signer: globalThis.window.__noiseDesktop });
  await win.x.load();
  assert.match(win.$('noise-id-card').textContent, /Confirm on this PC/);
  await press(win.$('noise-id-card'), 'Confirm on this PC…');
  await win.x.show(win.dm);
  await press(win.$('dm-route'), 'Agree…');
  assert.equal(alpha.route.epoch, 1);
  assert.equal(alpha.route.canonical_channel_id, 10);
  assert.match(win.$('dm-route').textContent, /Home conversation/);
});

test('a proposal changed under the person is not signed', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const s = fakeSigner(sam, alpha);
  const a = page(alpha, 2, { signer: s });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');
  await patProposes(alpha, pat);
  await a.x.show(a.dm);
  // The host now claims another conversation as home.
  alpha.proposal = { ...alpha.proposal, canonical_channel_id: 11 };
  await a.x.show(a.dm);
  await press(a.$('dm-route'), 'Agree…');
  assert.deepEqual(s.signed, ['bind', 'commit'], 'no route signature');
  assert.match(a.said.at(-1), /another conversation/);
  assert.equal(alpha.route, null);
});

test('stale and unlinked: unlinking stops the home; a new key needs a fresh link', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');
  await a.x.show(a.dm);
  await press(a.$('dm-route'), 'Make this home…');
  await patAccepts(alpha, pat);
  a.x.event({ kind: 'dm_route', channel_id: 10 }); await settle(); await settle();
  assert.match(a.$('dm-route').textContent, /Home conversation/);

  // Unlink asks first; Cancel changes nothing.
  const cancelled = press(a.$('noise-id-card'), 'Unlink');
  await a.answer(false);
  await cancelled;
  assert.ok(alpha.ids.has(2));
  const unlinking = press(a.$('noise-id-card'), 'Unlink');
  await a.answer(true);
  await unlinking;
  assert.equal(alpha.ids.has(2), false);
  assert.equal(alpha.route, null);
  await a.x.show(a.dm);
  assert.match(a.$('dm-route').textContent, /No home conversation/);
  assert.equal(a.x.sendBlocked(a.dm), null);
  assert.match(a.$('noise-id-card').textContent, /Link Noise ID…/);

  // Sam restores a different Noise ID on this PC: the card says so.
  const other = person();
  const b = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  await b.x.load(); await press(b.$('noise-id-card'), 'Link Noise ID…');
  const newPc = fakeSigner(other, alpha);
  await newPc.signIdentityBind({ challenge: b64(sha('x')), serverPin: alpha.pin, memberId: 2, origin: alpha.origin });
  const c = page(alpha, 2, { signer: newPc });
  await c.x.load();
  assert.match(c.$('noise-id-card').textContent, /different Noise ID/);
  // Replacing is asked first; Cancel keeps the old ID linked on the host.
  let replacing = press(c.$('noise-id-card'), 'Link this PC’s ID…');
  await c.answer(false);
  await replacing;
  assert.equal(alpha.ids.get(2).fingerprint, sam.fp);
  replacing = press(c.$('noise-id-card'), 'Link this PC’s ID…');
  await c.answer(true);
  await replacing;
  assert.equal(alpha.ids.get(2).fingerprint, other.fp);
});

test('a recreated account on the same server asks before this PC links it instead (4a)', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const s = fakeSigner(sam, alpha);
  // This PC linked Sam's old account (member 5) here before it was removed.
  s.bound.set(alpha.origin, 5);
  const a = page(alpha, 2, { signer: s });
  await a.x.load();
  assert.match(a.$('noise-id-card').textContent, /servers you link can recognise your account across servers/);
  let linking = press(a.$('noise-id-card'), 'Link Noise ID…');
  await a.answer(false);
  await linking;
  assert.equal(alpha.ids.has(2), false, 'nothing sent without the answer');
  linking = press(a.$('noise-id-card'), 'Link Noise ID…');
  await a.answer(true);
  await linking;
  assert.equal(alpha.ids.get(2).fingerprint, sam.fp);
  assert.equal(s.bound.get(alpha.origin), 2);
  assert.doesNotMatch(a.$('noise-id-card').textContent, /Confirm on this PC/);
});

test('after restoring a different ID, Confirm on this PC asks before replacing (4b)', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');
  // The launcher restored another ID: its per-server records are cleared.
  const restored = person();
  const b = page(alpha, 2, { signer: fakeSigner(restored, alpha) });
  await b.x.load();
  assert.match(b.$('noise-id-card').textContent, /hasn’t confirmed this link/);
  const before = alpha.calls.filter((c) => c.op === 'bind_identity').length;
  let confirming = press(b.$('noise-id-card'), 'Confirm on this PC…');
  await b.answer(false);
  await confirming;
  assert.equal(alpha.calls.filter((c) => c.op === 'bind_identity').length, before, 'no bind without the answer');
  assert.equal(alpha.ids.get(2).fingerprint, sam.fp);
  assert.match(b.$('noise-id-card').textContent, /hasn’t confirmed this link/, 'nothing recorded on this PC either');
  confirming = press(b.$('noise-id-card'), 'Confirm on this PC…');
  await b.answer(true);
  await confirming;
  assert.equal(alpha.ids.get(2).fingerprint, restored.fp);
  assert.equal(alpha.calls.filter((c) => c.op === 'bind_identity').at(-1).replace, true);
});

test('a waiting DM qualifies on the next message without a reload (W118)', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  alpha.exchanged = false;
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');
  await a.x.show(a.dm);
  assert.match(a.$('dm-route').textContent, /Available once you’ve both messaged/);
  const reads = () => alpha.calls.filter((c) => c.op === 'get_route').length;
  const before = reads();
  // Pat's reply arrives: the host has counted both directions.
  alpha.exchanged = true;
  a.x.chat(99);
  a.x.chat(10);
  await settle(); await settle();
  assert.equal(reads(), before + 1, 'only the waiting conversation is read again');
  assert.match(a.$('dm-route').textContent, /Choose one home conversation/);
  // Once qualified, messages read nothing more.
  a.x.chat(10);
  await settle();
  assert.equal(reads(), before + 1);
});

test('a host without the feature shows nothing and blocks nothing', async () => {
  const { alpha } = world();
  const a = page(alpha, 2);
  const x = createCrossDm({ $: a.$, element: (t, text) => Object.assign(new FakeNode(t), { _text: text || '' }), host: async () => { throw new HostError('unknown_area'); }, me: () => ({ member_id: 2 }), features: () => undefined, serverName: () => 'Alpha', status() {}, changed() {}, locked: () => false, select: () => false, openInbox() {} });
  await x.load();
  await x.show(a.dm);
  assert.equal(a.$('dm-route').hidden, true);
  assert.equal(a.$('noise-id-card').hidden, true);
  assert.equal(x.sendBlocked(a.dm), null);
  assert.equal(x.inboxContext(a.dm, 'Alpha'), 'Alpha');
  const y = createCrossDm({ $: a.$, element: (t, text) => new FakeNode(t), host: async () => assert.fail('no request when whoami lacks the feature'), me: () => ({ member_id: 2 }), features: () => ['other'], serverName: () => 'Alpha', status() {}, changed() {}, locked: () => false, select: () => false, openInbox() {} });
  await y.load();
});

test('a redirected send is read again, and a cancelled signature says nothing', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha, { answer: false }) });
  await a.x.load();
  await press(a.$('noise-id-card'), 'Link Noise ID…');
  assert.equal(a.said.length, 0, 'Cancelled is silent');
  assert.equal(buttons(a.$('noise-id-card')).find(n => n.textContent === 'Link Noise ID…').disabled,
    false, 'a cancelled signature can be retried without reopening the card');
  assert.equal(alpha.ids.has(2), false);
  assert.equal(a.x.sendRefused(10, new HostError('forbidden')), false);
  assert.equal(a.x.sendRefused(10, new HostError('conflict:dm_redirected')), true);
});

// The fake hosts answer with exactly the host's shapes: the pub fields of
// each struct in src/cross_dm.rs, and the json! replies it builds.
test('fixtures match src/cross_dm.rs field for field', async () => {
  const rust = readFileSync(new URL('../src/cross_dm.rs', import.meta.url), 'utf8');
  const fields = (name) => {
    const body = new RegExp('pub struct ' + name + ' \\{([\\s\\S]*?)\\n\\}').exec(rust)?.[1];
    assert.ok(body, name);
    return [...body.matchAll(/^\s*pub (\w+):/gm)].map((m) => m[1]).sort();
  };
  const keys = (o) => Object.keys(o).sort();
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const s = fakeSigner(sam, alpha);
  const a = page(alpha, 2, { signer: s });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');
  const call = alpha.as(2);
  assert.deepEqual(keys(await call({ op: 'identity_challenge' })), fields('IdentityChallenge'));
  const status = await call({ op: 'identity_status' });
  assert.deepEqual(keys(status), ['bound', 'identity', 'member_id', 'server_pin']);
  assert.deepEqual(keys(status.identity), fields('IdentityProof'));
  const peer = await call({ op: 'peer_identity', channel_id: 10 });
  assert.deepEqual(keys(peer), ['channel_id', 'identity', 'pair_id', 'peer_id', 'reciprocal_contact', 'server_pin']);
  await a.x.show(a.dm);
  await press(a.$('dm-route'), 'Make this home…');
  assert.deepEqual(keys(alpha.proposal), fields('RouteProposal'));
  const accepted = await patAccepts(alpha, pat);
  assert.deepEqual(keys(accepted), fields('DmRouteStatus'));
  assert.deepEqual(keys(accepted.active_route), fields('SignedDmRoute'));
  assert.deepEqual(keys(await call({ op: 'list_routes' })), ['routes']);
  assert.deepEqual(keys(await call({ op: 'decline_route', channel_id: 10 })), ['channel_id', 'declined']);
  // The requests the page sends name only fields the host's Command takes.
  const command = /pub enum Command \{([\s\S]*?)\n\}/.exec(rust)[1];
  for (const c of alpha.calls.filter((c) => c.actor === 2)) {
    const variant = c.op.replace(/(^|_)(\w)/g, (_, __, ch) => ch.toUpperCase());
    const m = new RegExp('\\n    ' + variant + '(?: \\{([\\s\\S]*?)\\})?,').exec(command);
    assert.ok(m, 'no Command::' + variant);
    const allowed = [...(m[1] || '').matchAll(/(\w+):/g)].map((x) => x[1]);
    for (const k of Object.keys(c)) if (k !== 'op' && k !== 'actor') assert.ok(allowed.includes(k), c.op + ' sends ' + k);
  }
  assert.equal((await call({ op: 'unbind_identity' })).unbound, true);
});

test('an older signer without deferred commit still links; a current one commits after the host', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const s = fakeSigner(sam, alpha, { defer: false });
  const a = page(alpha, 2, { signer: s });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');
  assert.equal(alpha.ids.get(2).fingerprint, sam.fp);
  assert.deepEqual(s.signed, ['bind']);
  const d = fakeSigner(sam, alpha);
  const b = page(alpha, 2, { signer: d });
  await b.x.load(); await press(b.$('noise-id-card'), 'Confirm on this PC…');
  assert.deepEqual(d.signed, ['bind', 'commit'], 'committed only after the host accepted');
});

test('decline on Alpha then propose on Bravo advances epoch cleanly without equivocating (#2)', async () => {
  const { sam, pat, alpha, bravo } = world();
  await patLinks(alpha, pat);
  await patLinks(bravo, pat);
  // Shared key-wide routeEpochs simulates one Windows PC's `route_epochs.bin`.
  const routeEpochs = new Map();

  // 1. Sam links and proposes Alpha (epoch 1); Pat declines on Alpha (last_epoch stays 0).
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha, { routeEpochs }) });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');
  await a.x.show(a.dm);
  await press(a.$('dm-route'), 'Make this home…');
  assert.equal(alpha.proposal.epoch, 1);
  await alpha.as(3)({ op: 'decline_route', channel_id: 10 });
  assert.equal(alpha.lastEpoch, 0);

  // 2. On Bravo (last_epoch = 0), Pat proposes epoch 1: Sam's Agree is strictly
  // pinned and refused by anti-equivocation (no equivocation on epoch 1).
  const b = page(bravo, 7, { signer: fakeSigner(sam, bravo, { routeEpochs }) });
  await b.x.load(); await press(b.$('noise-id-card'), 'Link Noise ID…');
  await patProposes(bravo, pat, 1);
  await b.x.show(b.dm);
  await press(b.$('dm-route'), 'Agree…');
  assert.equal(bravo.route, null);
  assert.match(b.said.at(-1), /Route epoch already signed/);

  // 3. Sam declines Pat's epoch-1 proposal and proposes Bravo instead:
  // signer advances epoch to 2, cross-dm.mjs sends epoch 2, Pat accepts cleanly!
  await press(b.$('dm-route'), 'Decline');
  await press(b.$('dm-route'), 'Make this home…');
  assert.equal(bravo.proposal.epoch, 2);
  assert.equal(bravo.proposal.canonical_server_pin, bravo.pin);
  assert.equal(bravo.proposal.canonical_channel_id, 42);
  await patAccepts(bravo, pat);
  assert.equal(bravo.route.epoch, 2);
  assert.equal(bravo.route.canonical_server_pin, bravo.pin);
});

test('propose guards safe integer overflow and rejects out-of-range signer epochs', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const s = fakeSigner(sam, alpha);
  const a = page(alpha, 2, { signer: s });
  await a.x.load(); await press(a.$('noise-id-card'), 'Link Noise ID…');

  // Signer returns unsafe integer epoch -> refused before propose_route.
  const origSign = s.signDmRoute;
  s.signDmRoute = async (req) => ({ ...(await origSign(req)), epoch: Number.MAX_SAFE_INTEGER + 1 });
  await a.x.show(a.dm);
  await press(a.$('dm-route'), 'Make this home…');
  assert.equal(alpha.proposal, null);
  assert.match(a.said.at(-1), /didn’t match this conversation/);

  // Host already at MAX_SAFE_INTEGER -> refused cleanly before calling signer.
  s.signDmRoute = async () => assert.fail('must not call signer on overflow');
  alpha.lastEpoch = Number.MAX_SAFE_INTEGER;
  await a.x.show(a.dm);
  await press(a.$('dm-route'), 'Make this home…');
  assert.equal(alpha.proposal, null);
  assert.match(a.said.at(-1), /can’t create another home route/);
});

// ------------------------------------------------------------ review fixes (medium DM findings)
test('a refresh keeps keyboard focus on the same control, and a finished action keeps it in the bar', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  await a.x.load();
  await press(a.$('noise-id-card'), 'Link Noise ID…');
  await a.x.show(a.dm);
  const before = buttons(a.$('dm-route')).find((n) => n.textContent === 'Paste route…');
  before.focus();
  // Unchanged: nothing is drawn again.
  a.x.render();
  await a.x.load({ force: true });
  assert.equal(buttons(a.$('dm-route')).find((n) => n.textContent === 'Paste route…'), before, 'the same node stays');
  assert.equal(document.activeElement, before);
  // Changed under focus (Pat suggests): focus stays in the bar.
  await patProposes(alpha, pat);
  a.x.event({ kind: 'dm_route', channel_id: 10 });
  await settle(); await settle();
  assert.match(a.$('dm-route').textContent, /suggests/);
  assert.ok(a.$('dm-route').contains(document.activeElement), 'focus moved to a control in the bar, not the page');
  // An action that replaces its own button: focus lands in the bar again.
  const agree = buttons(a.$('dm-route')).find((n) => n.textContent === 'Agree…');
  agree.focus();
  await agree.onclick(agree);
  await settle();
  assert.match(a.$('dm-route').textContent, /Home conversation/);
  assert.ok(a.$('dm-route').contains(document.activeElement));
  // The Settings card too.
  const unlink = buttons(a.$('noise-id-card')).find((n) => n.textContent === 'Unlink');
  unlink.focus();
  await a.x.load({ force: true });
  assert.equal(document.activeElement, unlink, 'the card is not redrawn when nothing changed');
});

test('a contact’s Noise ID shows on their card without opening the DM this session', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha) });
  await a.x.load();
  assert.equal(a.x.memberSection(3), null, 'not known yet: asked for');
  await settle();
  assert.equal(a.cards, 1, 'the open card is told');
  assert.match(a.x.memberSection(3).textContent, new RegExp(shortNoiseId(pat.fp)));
  assert.equal(alpha.calls.filter((c) => c.op === 'peer_identity').length, 1, 'asked once');
  a.x.memberSection(3);
  assert.equal(alpha.calls.filter((c) => c.op === 'peer_identity').length, 1);
  // Someone without a DM here: nothing asked.
  assert.equal(a.x.memberSection(99), null);
  await settle();
  assert.equal(alpha.calls.filter((c) => c.op === 'peer_identity').length, 1);
  // Not qualified (W118): asked, nothing shown, not asked again.
  const { alpha: other } = world();
  other.exchanged = false;
  await patLinks(other, pat);
  const o = page(other, 2);
  await o.x.load();
  o.x.memberSection(3);
  await settle();
  assert.equal(o.x.memberSection(3), null);
  assert.equal(o.cards, 0);
  assert.equal(other.calls.filter((c) => c.op === 'peer_identity').length, 1);
});

test('a route whose keys are not these two people’s is refused before it is shown', () => {
  const route = { pair_id: 'd'.repeat(64), key_lo: 'A'.repeat(43), key_hi: 'B'.repeat(43), canonical_server_pin: 'a'.repeat(64), canonical_channel_id: 10, epoch: 1, sig_lo: 'C'.repeat(86), sig_hi: 'D'.repeat(86) };
  const ctx = { pairId: 'd'.repeat(64), ownPin: 'b'.repeat(64), channelId: 42, lastEpoch: 0 };
  assert.equal(checkRoute(route, { ...ctx, keys: ['B'.repeat(43), 'A'.repeat(43)] }), null);
  assert.match(checkRoute(route, { ...ctx, keys: ['A'.repeat(43), 'E'.repeat(43)] }), /different conversation/);
});

test('a failed read keeps the bar but offers nothing that writes and shows no held ID; a reply drops it', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const failing = new Set();
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha), failing });
  await a.x.load();
  await press(a.$('noise-id-card'), 'Link Noise ID…');
  await a.x.show(a.dm);
  assert.match(a.x.memberSection(3).textContent, new RegExp(shortNoiseId(pat.fp)));
  const paste = buttons(a.$('dm-route')).find((n) => n.textContent === 'Paste route…');
  paste.focus();
  // Offline for a moment: same bar and focus, actions off, no ID shown.
  failing.add('get_route'); failing.add('peer_identity');
  await a.x.show(a.dm);
  await settle();
  assert.equal(a.$('dm-route').hidden, false, 'the bar stays');
  assert.match(a.$('dm-route').textContent, /Choose one home conversation/);
  assert.match(a.$('dm-route').textContent, /Couldn’t check/);
  assert.ok(buttons(a.$('dm-route')).every((n) => n.disabled), 'nothing that signs or writes');
  assert.equal(a.x.memberSection(3), null, 'no held Noise ID while unsure');
  assert.equal(a.x.memberSig(3), '');
  const before = alpha.calls.length;
  await buttons(a.$('dm-route')).find((n) => n.textContent === 'Make this home…').onclick();
  assert.equal(alpha.calls.length, before, 'refused without asking the host');
  assert.equal(document.activeElement, a.composer, 'focus on a surviving control, not the page');
  // Back, and Pat has unlinked meanwhile: the reply replaces the held ID.
  failing.clear();
  await alpha.as(3)({ op: 'unbind_identity' });
  await a.x.show(a.dm);
  await settle();
  assert.equal(a.x.memberSection(3), null);
  assert.equal(a.x.memberSig(3), '');
  assert.equal(a.$('dm-route').hidden, true, 'nothing left to offer');
});

test('a removed DM (the host answers not_found) drops what was held', async () => {
  const { sam, pat, alpha } = world();
  await patLinks(alpha, pat);
  const failing = new Map();
  const a = page(alpha, 2, { signer: fakeSigner(sam, alpha), failing });
  await a.x.load();
  await press(a.$('noise-id-card'), 'Link Noise ID…');
  await a.x.show(a.dm);
  assert.ok(a.x.memberSection(3));
  buttons(a.$('dm-route'))[0].focus();
  failing.set('get_route', 'not_found').set('peer_identity', 'not_found');
  await a.x.show(a.dm);
  await settle();
  assert.equal(a.x.memberSection(3), null);
  assert.equal(a.$('dm-route').hidden, true);
  assert.equal(document.activeElement, a.composer, 'focus moved to the composer when the bar went');
});
