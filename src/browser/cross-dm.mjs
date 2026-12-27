// Linked direct messages across independent servers (W113 A, W114 A, W118 A).
//
// A person may link their account on a server to their Noise ID: one
// Ed25519 key kept by the Noise app on their computer (the trusted native
// signer, window.__noiseDesktop). Linking is opt-in per server, and only
// the people they have a DM with there can read it (the host's
// peer_identity). Nicknames stay per server. A matching name never links
// anything: only the two keys do.
//
// Two linked people in an existing DM may choose ONE home conversation for
// new messages. Both sign it on the home server; either can copy the
// co-signed route and apply it in the same DM on another server, which then
// shows its earlier conversation read-only with a way to the home. History
// never moves. Nothing here signs: the browser and phone read, switch and
// send at home, and copy or paste the public route. Nothing leaves this
// origin but what the host already has, and nothing opens another server
// without a click; the home a route names is opened only among the servers
// this device already lists (window.NoiseShell), and the page there checks
// that it is the home before showing it (arrive).
//
// Wire: area "cross_dm" (src/cross_dm.rs Command). Signer: the desktop
// app's server-page bridge (getIdentityStatus, signIdentityBind,
// signDmRoute, clearIdentityBinding).
//
// Both people must have sent each other ordinary messages on a server
// before either sees the other's Noise ID there or can choose a home
// (W118): an empty conversation or an invite discloses nothing.

import { isMacApp } from './mac-settings.mjs';

const HEX64 = /^[0-9a-f]{64}$/;
const B64_32 = /^[A-Za-z0-9_-]{43}$/;
const B64_64 = /^[A-Za-z0-9_-]{86}$/;
const ROUTE_KEYS = ['pair_id', 'key_lo', 'key_hi', 'canonical_server_pin', 'canonical_channel_id', 'epoch', 'sig_lo', 'sig_hi'];
const HOMES_KEY = 'noise.dmHomes.v1';
const safeId = (n) => Number.isSafeInteger(n) && n >= 1;

// The short form of a Noise ID shown on profiles: the first 12 hex digits
// of the 64-hex fingerprint, upper case, in three groups of four
// ("3FA9 0C1D 77B2"), as the desktop app's confirmation and launcher show it.
export function shortNoiseId(fingerprint) {
  if (typeof fingerprint !== 'string' || !HEX64.test(fingerprint)) return '';
  const head = fingerprint.slice(0, 12).toUpperCase();
  return head.slice(0, 4) + ' ' + head.slice(4, 8) + ' ' + head.slice(8);
}

// The agreement an Open home address carries (#dm-home=pin.channel.digest):
// SHA-256 over the pair, the home's key and conversation and the epoch.
// The home page computes it from its own active route and opens the
// conversation only on a match, so a relinked account, another pair or an
// older agreement never opens.
export async function homeDigest(route) {
  const bytes = (h) => Uint8Array.from(h.match(/../g), (x) => parseInt(x, 16));
  const i64 = (n) => { const b = new Uint8Array(8); new DataView(b.buffer).setBigInt64(0, BigInt(n)); return b; };
  const parts = [new TextEncoder().encode('noise/dm-home/v1\0'), bytes(route.pair_id), bytes(route.canonical_server_pin), i64(route.canonical_channel_id), i64(route.epoch)];
  const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) { all.set(p, at); at += p.length; }
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', all));
  return [...digest].map((b) => b.toString(16).padStart(2, '0')).join('');
}

// A server's key, for comparing by eye: never a place to go.
export const shortPin = (pin) => HEX64.test(pin || '') ? pin.slice(0, 4) + ' ' + pin.slice(4, 8) + ' … ' + pin.slice(-4) : '';

// A pasted route: exactly the co-signed token, nothing more. Returns
// { route } or { error } (text for the person pasting).
export function parseRoute(text) {
  let value;
  try { value = JSON.parse(String(text || '').trim()); } catch { return { error: 'That isn’t a home route. Copy it again from the home conversation.' }; }
  if (value && typeof value === 'object' && value.route && typeof value.route === 'object' && Object.keys(value).length === 1) value = value.route;
  if (!value || typeof value !== 'object' || Array.isArray(value)) return { error: 'That isn’t a home route. Copy it again from the home conversation.' };
  const keys = Object.keys(value);
  if (keys.length !== ROUTE_KEYS.length || !ROUTE_KEYS.every((k) => keys.includes(k))) return { error: 'That route is incomplete. Copy it again from the home conversation.' };
  const ok = HEX64.test(value.pair_id) && HEX64.test(value.canonical_server_pin)
    && B64_32.test(value.key_lo) && B64_32.test(value.key_hi) && value.key_lo !== value.key_hi
    && B64_64.test(value.sig_lo) && B64_64.test(value.sig_hi)
    && safeId(value.canonical_channel_id) && safeId(value.epoch);
  if (!ok) return { error: 'That route is damaged. Copy it again from the home conversation.' };
  return { route: Object.fromEntries(ROUTE_KEYS.map((k) => [k, value[k]])) };
}

// Before a pasted route goes to this host: it must be for these two
// people, name another server's conversation (or exactly this one), and be
// newer than what this conversation already knows. The host verifies both
// signatures; a mismatch here sends nothing.
// `keys`: both linked keys here (yours and theirs), when known: the route's
// two keys must be exactly these.
export function checkRoute(route, { pairId, ownPin, channelId, lastEpoch = 0, keys = null }) {
  if (!pairId) return 'Both of you need a linked Noise ID on this server first.';
  if (route.pair_id !== pairId) return 'That route is for a different conversation.';
  if (keys && (keys.length !== 2 || !keys.includes(route.key_lo) || !keys.includes(route.key_hi))) return 'That route is for a different conversation.';
  if (route.canonical_server_pin === ownPin && route.canonical_channel_id !== channelId) return 'That route names another conversation on this server.';
  if (route.epoch <= lastEpoch) return 'This conversation already has that route or a newer one.';
  return null;
}

// Before agreeing to a peer's proposal: it names this server and this
// conversation, and comes from the key the peer linked here.
export function checkProposal(p, { ownPin, channelId, peerKey, pairId, myId }) {
  if (!p) return 'There’s nothing to agree to.';
  if (p.proposer_member_id === myId) return 'You suggested this. Wait for the other person to agree.';
  if (p.canonical_server_pin !== ownPin || p.canonical_channel_id !== channelId) return 'That suggestion names another conversation.';
  if (!peerKey || p.proposer_public_key !== peerKey) return 'Their Noise ID changed since they suggested this.';
  if (!pairId || p.pair_id !== pairId) return 'Their Noise ID changed since they suggested this.';
  return null;
}

// What one DM shows, from the host's replies:
//  off      the host has no linked DMs (or a guest, or locked)
//  none     nothing to show (one of you is not linked, no history)
//  waiting  you are linked, but you haven't both messaged here yet (W118)
//  ready    both linked here: may choose this as home
//  sent     you suggested this as home; waiting
//  asked    they suggested this as home
//  home     this is the home conversation
//  earlier  another conversation is home; this one is read-only
//  stopped  a home was stopped; new messages go here again
export function dmView({ supported, identity, peer, route, myId }) {
  if (!supported || !route) return { kind: 'off' };
  if (route.role === 'canonical' && route.active_route) return { kind: 'home', route: route.active_route };
  if (route.role === 'redirect' && route.active_route) return { kind: 'earlier', route: route.active_route };
  const p = route.pending_proposal;
  if (!p && (route.reciprocal_contact === false || peer?.reciprocal_contact === false)) return identity?.bound ? { kind: 'waiting' } : { kind: 'none' };
  if (p && p.proposer_member_id === myId) return { kind: 'sent', proposal: p };
  if (p) return { kind: 'asked', proposal: p };
  const linked = !!identity?.bound && !!peer?.identity && !!peer?.pair_id;
  if (route.last_epoch > 0) return { kind: 'stopped', linked };
  return linked ? { kind: 'ready' } : { kind: 'none' };
}

function readHomes() {
  try {
    const v = JSON.parse(localStorage.getItem(HOMES_KEY) || '{}');
    return v && typeof v === 'object' && !Array.isArray(v) ? v : {};
  } catch { return {}; }
}
function writeHomes(map) {
  try { localStorage.setItem(HOMES_KEY, JSON.stringify(map)); } catch {}
}

const errorCode = (e) => String(e?.message || e || '');
// Not until both have messaged here (W118).
const notYet = (e) => errorCode(e) === 'conflict:reciprocal_contact_required';
// The host answered (the DM or its peer is gone, or access changed): what
// was held for it is dropped. Anything else (offline, busy) is transient.
const answered = (e) => /^(not_found|forbidden|conflict:|invalid_)/.test(errorCode(e));
// A host without this feature answers its unknown area this way.
const unsupported = (e) => /^(unknown_area|unknown_op|invalid_request|bad_request|not_supported|unsupported)/.test(errorCode(e));

// `dmWith(memberId)`: this server's DM with that member, if any (the member
// card reads their Noise ID without the DM being opened first).
// `profileChanged()`: a contact's Noise ID arrived (redraw an open card).
// `restFocus()`: where keyboard focus goes when the bar it was in goes away
// (the composer, or another control that survives).
export function createCrossDm({ $, element, host, me, features, serverName, status, changed, locked, select, openInbox, dmWith = () => null, profileChanged = () => {}, restFocus = () => null }) {
  let supported = null;
  let identity = null; // identity_status reply
  let signerLocal = null; // getIdentityStatus reply from the local app
  const routes = new Map(); // channel_id → DmRouteStatus
  const peers = new Map(); // channel_id → peer_identity reply
  let current = null; // the DM on screen
  let busy = false;
  let arrival = null; // { pin, channel }
  let generation = 0;
  const looked = new Set(); // DM channels whose peer_identity a member card asked for
  // DMs whose route or peer could not be read just now (offline, busy):
  // the bar keeps what it showed, but nothing that signs or writes is
  // offered and no Noise ID is shown from the held reply until the host
  // answers again.
  const unsure = new Set();
  let refocus = null; // the control an action started from (its data-key)

  const mac = isMacApp();
  const computer = mac ? 'Mac' : 'PC';
  const signer = () => {
    // The Mac app exposes the Windows methods only for supported accounts.
    if (mac && (!window.noiseMac.features?.includes('noiseId') || !me()?.username)) return null;
    const d = window.__noiseDesktop;
    return d && typeof d.signIdentityBind === 'function' && typeof d.signDmRoute === 'function' ? d : null;
  };
  const ownPin = () => identity?.server_pin || '';
  const myId = () => me()?.member_id;
  const shell = () => window.NoiseShell || {};

  async function call(cmd) { return host({ ...cmd }); }

  function reset() {
    generation++;
    supported = null; identity = null; signerLocal = null; current = null; busy = false; loadedAt = 0;
    routes.clear(); peers.clear(); looked.clear(); unsure.clear();
    render();
  }

  let loadedAt = 0;
  // `force`: read again even if read in the last 30 s (refreshes are often).
  async function load({ force = false } = {}) {
    if (!force && supported != null && Date.now() - loadedAt < 30_000) { resolveArrival(); return; }
    const gen = ++generation;
    loadedAt = Date.now();
    if (locked()) { render(); return; }
    // Hosts with this feature say so in whoami (dm-host.md).
    const list = features();
    if (Array.isArray(list) && !list.includes('cross_server_dms')) { supported = false; render(); changed(); return; }
    try {
      const [who, list] = await Promise.all([call({ op: 'identity_status' }), call({ op: 'list_routes' })]);
      if (gen !== generation) return;
      supported = true;
      identity = who;
      // The DM on screen keeps what show() read until it is read again
      // below: list_routes leaves out a conversation with no route, and the
      // bar must not vanish (and take focus with it) on every refresh.
      const open = current && routes.get(current.channel_id);
      routes.clear();
      looked.clear();
      for (const r of Array.isArray(list?.routes) ? list.routes : []) if (safeId(r?.channel_id)) routes.set(r.channel_id, r);
      if (open && !routes.has(current.channel_id)) routes.set(current.channel_id, open);
    } catch (e) {
      if (gen !== generation) return;
      if (unsupported(e)) supported = false;
      // Anything else (offline, busy): what is known stays.
    }
    await readSigner(gen);
    if (gen !== generation) return;
    render();
    changed();
    resolveArrival();
    if (current) show(current);
  }

  async function readSigner(gen = generation) {
    const d = signer();
    if (!d || typeof d.getIdentityStatus !== 'function' || !safeId(myId())) { signerLocal = null; return; }
    try {
      const r = await d.getIdentityStatus({ memberId: myId() });
      if (gen === generation) signerLocal = r && typeof r === 'object' ? r : null;
    } catch { if (gen === generation) signerLocal = null; }
  }

  // The DM on screen (or none): its route and the peer's Noise ID.
  async function show(c) {
    current = c?.isDm && safeId(c.channel_id) ? c : null;
    render();
    if (!current || !supported) return;
    const id = current.channel_id, gen = generation;
    const [route, peer] = await Promise.allSettled([
      call({ op: 'get_route', channel_id: id }),
      call({ op: 'peer_identity', channel_id: id }),
    ]);
    if (gen !== generation) return;
    if ([route, peer].some((r) => r.status === 'rejected' && unsupported(r.reason))) { supported = false; render(); return; }
    const before = JSON.stringify(routes.get(id) || null);
    let transient = false;
    if (route.status === 'fulfilled') routes.set(id, route.value);
    else if (answered(route.reason)) routes.delete(id);
    else transient = true;
    // A reply replaces what was held, so an unlinked or changed ID never
    // lingers; only a failed read keeps it, and then marked unsure.
    if (peer.status === 'fulfilled' && peer.value) peers.set(id, peer.value);
    else if (peer.status === 'fulfilled' || answered(peer.reason)) peers.delete(id);
    else transient = true;
    if (transient) unsure.add(id); else unsure.delete(id);
    if (before !== JSON.stringify(routes.get(id) || null)) changed();
    if (current?.channel_id === id) render();
  }

  // A host event: dm_route (a channel's route or proposal changed, or a
  // participant linked, unlinked, changed key or was removed).
  function event(ev) {
    if (!supported || !ev) return;
    if (ev.kind === 'dm_route' && safeId(ev.channel_id)) {
      // On screen: the route and the peer's key (which may have changed) together.
      if (current?.channel_id === ev.channel_id) show(current);
      else {
        const gen = generation;
        call({ op: 'get_route', channel_id: ev.channel_id }).then((r) => {
          if (gen !== generation) return;
          routes.set(ev.channel_id, r);
          changed();
        }).catch(() => {});
        peers.delete(ev.channel_id);
        looked.delete(ev.channel_id);
      }
      // Your own link may have changed on another device: read at the next refresh.
      loadedAt = 0;
    }
  }

  const viewOf = (c) => dmView({ supported, identity, peer: peers.get(c.channel_id), route: routes.get(c.channel_id), myId: myId() });

  // The composer's reason (app.mjs sendBlocked): earlier conversations only.
  function sendBlocked(c) {
    if (!c?.isDm || locked()) return null;
    const r = routes.get(c.channel_id);
    return r?.role === 'redirect' ? 'New messages continue in your home conversation' : null;
  }

  // A message in a DM that was waiting for both to have messaged (W118):
  // it may qualify now, so its route and the peer's ID are read again.
  function chat(channelId) {
    if (!supported || !safeId(channelId)) return;
    if (routes.get(channelId)?.reciprocal_contact === false || peers.get(channelId)?.reciprocal_contact === false) event({ kind: 'dm_route', channel_id: channelId });
  }

  // history.send_message refused with conflict:dm_redirected: the route
  // changed under the composer. It is read again (the draft stays unsent).
  function sendRefused(channelId, err) {
    if (errorCode(err) !== 'conflict:dm_redirected' || !safeId(channelId)) return false;
    event({ kind: 'dm_route', channel_id: channelId });
    return true;
  }

  // The inbox row's second line.
  function inboxContext(c, here) {
    if (!c?.isDm || !supported) return here;
    const r = routes.get(c.channel_id);
    if (r?.role === 'canonical') return 'Home · ' + here;
    if (r?.role === 'redirect') {
      const home = homeName(r.active_route?.canonical_server_pin);
      return 'Earlier · ' + (home ? 'continues on ' + home : 'read-only');
    }
    if (r?.pending_proposal && r.pending_proposal.proposer_member_id !== myId()) return 'Home suggested · ' + here;
    return here;
  }
  const signature = () => supported ? JSON.stringify([...routes].map(([id, r]) => [id, r.role, r.pending_proposal?.proposer_member_id ?? 0, r.active_route?.canonical_server_pin || '']).concat([readHomes()])) : '';

  // ---------------------------------------------------------- the home
  // The home's server among those this device lists: the person's own
  // choice (rememberHome), kept only while that server is still listed.
  // Never a URL from a route.
  function homeOrigin(pin) {
    if (!HEX64.test(pin || '')) return null;
    const servers = shell().otherServers?.() || [];
    const listed = (origin) => servers.find((s) => s.origin === origin);
    const chosen = readHomes()[pin];
    return typeof chosen === 'string' && listed(chosen) ? chosen : null;
  }
  function homeName(pin) {
    const origin = homeOrigin(pin);
    return origin ? (shell().otherServers?.() || []).find((s) => s.origin === origin)?.name || null : null;
  }
  function rememberHome(pin, origin) {
    const map = readHomes();
    if (origin) map[pin] = origin; else delete map[pin];
    writeHomes(map);
  }
  // A server picked as home is remembered only once the person has
  // confirmed it against the key the route names; it is opened then, and
  // the page there shows the conversation only if it has that key (arrive).
  // A matching name proves nothing (W113).
  async function confirmHome(route, c, origin) {
    const server = (shell().otherServers?.() || []).find((s) => s.origin === origin);
    if (!server) return false;
    if (!(await ask({
      title: 'Open ' + server.name + ' as home?',
      text: 'New messages with ' + c.name + ' continue on a server with key ' + shortPin(route.canonical_server_pin) + '. '
        + server.name + ' shows the conversation only if it has that key. You can change the server here later.',
      confirm: 'Open ' + server.name,
    }))) return false;
    rememberHome(route.canonical_server_pin, origin);
    changed();
    render();
    await openHome(route);
    return true;
  }
  function changeHome(route) {
    rememberHome(route.canonical_server_pin, null);
    changed();
    render();
  }
  async function openHome(route) {
    const origin = homeOrigin(route.canonical_server_pin);
    if (!origin || !safeId(route.canonical_channel_id)) return;
    const digest = await homeDigest(route);
    shell().openServerInbox?.(origin, '#dm-home=' + route.canonical_server_pin + '.' + route.canonical_channel_id + '.' + digest);
  }

  // Arriving from another server's earlier conversation
  // (#dm-home=pin.channel.digest): shown only if this server has that key,
  // that conversation is home here, and its agreement (pair, home, epoch)
  // is the one the earlier conversation named.
  function arrive(pin, channelId, digest) {
    arrival = HEX64.test(pin) && safeId(channelId) && HEX64.test(digest || '') ? { pin, channel: channelId, digest } : null;
  }
  async function resolveArrival() {
    if (!arrival || !supported || !identity) return;
    const { pin, channel, digest } = arrival;
    arrival = null;
    if (pin !== ownPin()) { status('This server isn’t the home for that conversation. Choose another server in the earlier conversation.'); openInbox(); return; }
    try {
      const r = await call({ op: 'get_route', channel_id: channel });
      routes.set(channel, r);
      const route = r.role === 'canonical' ? r.active_route : null;
      if (!route || route.canonical_channel_id !== channel || route.canonical_server_pin !== pin) throw new Error('not_home');
      if (await homeDigest(route) !== digest) throw new Error('other_agreement');
      if (!select(channel)) throw new Error('not_found');
    } catch {
      status('That conversation isn’t a home conversation here.');
      openInbox();
    }
  }

  // ---------------------------------------------------------- actions
  async function act(button, work) {
    if (busy) return;
    busy = true;
    const key = button?.dataset?.key;
    const origin = button?.closest?.('#dm-route, #noise-id-card');
    if (button) button.disabled = true;
    try { await work(); }
    catch (e) { const why = errorCode(e); if (why !== 'Cancelled') status(messageFor(why)); }
    finally {
      busy = false;
      // Cancellation can leave the model unchanged. In that case render()
      // keeps this very button, including any temporary disabled state.
      if (button) button.disabled = false;
      refocus = key ? { origin, key } : null;
      try { render(); } finally { refocus = null; }
    }
  }
  function messageFor(code) {
    if (notYet(code)) return 'Available once you’ve both messaged.';
    if (code.startsWith('conflict:')) return 'That changed in the meantime. Check the conversation again.';
    if (code === 'forbidden' || code === 'not_found') return 'You can’t do that in this conversation.';
    if (code.startsWith('invalid_input')) return 'The server refused that. Nothing changed.';
    // The signer's own messages are written for people (dm-signer.md 2.5).
    return code && code.length < 120 && !/[{}<>]/.test(code) ? code : 'That didn’t work. Nothing changed.';
  }

  // Link this account to the local Noise ID. Two replacements are
  // never implied; each is asked first, after the person has seen why:
  //  - this computer last linked another account here (a recreated or switched
  //    account): the signer is asked again with replace;
  //  - this account here is linked to a different ID (a restored or new
  //    key): the host is asked to replace it, which stops home
  //    conversations tied to the old ID.
  // Whatever happens, both the host's and this computer's records are read again.
  async function link(button) {
    const d = signer();
    if (!d) return;
    await act(button, async () => {
      try {
        const ch = await call({ op: 'identity_challenge' });
        // The host names the origin it saw; it must be this page's.
        if (ch.origin !== location.origin) throw new Error('This page’s address doesn’t match the server. Nothing changed.');
        const request = {
          challenge: ch.challenge, serverPin: ch.server_pin, memberId: ch.member_id, origin: ch.origin,
          accountLabel: (me()?.display_name || 'You').slice(0, 80), expiresAt: ch.expires_at, replace: false,
          // This computer records the link only once the host has accepted it.
          ...(typeof d.commitIdentityBinding === 'function' ? { deferCommit: true } : {}),
        };
        let signed;
        try { signed = await d.signIdentityBind(request); }
        catch (e) {
          if (!/^Wrong account for this server/.test(errorCode(e))) throw e;
          if (!(await ask({
            title: `Use this ${computer}’s Noise ID for this account?`,
            text: `This ${computer} last linked its Noise ID to a different account on ` + serverName() + '. Link it to the account you’re signed in to now instead? The other account keeps its server link until it’s unlinked there.',
            confirm: 'Link to this account',
          }))) throw new Error('Cancelled');
          signed = await d.signIdentityBind({ ...request, replace: true });
        }
        if (signed.serverPin !== ch.server_pin || signed.memberId !== ch.member_id || signed.challenge !== ch.challenge || signed.origin !== ch.origin) throw new Error('The signed answer didn’t match this server. Nothing changed.');
        const linked = identity?.bound ? identity.identity?.fingerprint : null;
        const bind = async (replace) => {
          const proof = await send(replace);
          if (request.deferCommit) await d.commitIdentityBinding(proof);
          return proof;
        };
        const send = (replace) => call({ op: 'bind_identity', public_key: signed.publicKey, origin: signed.origin, challenge: signed.challenge, issued_at: signed.issuedAt, signature: signed.signature, replace });
        const confirmReplace = () => ask({
          title: 'Replace the Noise ID linked here?',
          text: 'This account on ' + serverName() + ' is linked to Noise ID ' + (linked ? shortNoiseId(linked) : 'another ID') + `. This ${computer}’s is ` + shortNoiseId(signed.fingerprint)
            + '. Replacing it stops home conversations tied to the old ID, and your contacts here will see a different ID. Compare the full IDs if you’re not sure.',
          confirm: 'Replace', danger: true,
        });
        if (linked && linked !== signed.fingerprint) {
          if (!(await confirmReplace())) throw new Error('Cancelled');
          await bind(true);
        } else {
          try { await bind(false); }
          catch (e) {
            // Linked to another ID since this page last read it.
            if (errorCode(e) !== 'conflict:identity_already_bound' || !(await confirmReplace())) throw e;
            await bind(true);
          }
        }
        status('Your Noise ID is linked on ' + serverName() + '.');
      } finally {
        peers.clear();
        await load({ force: true });
      }
    });
  }
  async function unlink(button) {
    if (!(await ask({
      title: 'Unlink your Noise ID here?',
      text: 'People you message on ' + serverName() + ' stop seeing it. Home conversations here stop, and new messages stay in each server’s own conversation. Your messages stay where they are.',
      confirm: 'Unlink', danger: true,
    }))) return;
    await act(button, async () => {
      await call({ op: 'unbind_identity' });
      try { await signer()?.clearIdentityBinding?.(); } catch {}
      peers.clear();
      await load({ force: true });
      status('Your Noise ID is no longer linked here.');
    });
  }

  async function propose(button, c) {
    if (unsure.has(c.channel_id)) return;
    const d = signer(), peer = peers.get(c.channel_id), r = routes.get(c.channel_id);
    if (!d || !peer?.identity || !peer.pair_id || !identity?.bound) return;
    const baseEpoch = Math.max(r?.last_epoch || 0, r?.pending_proposal?.epoch || 0);
    if (!Number.isSafeInteger(baseEpoch) || baseEpoch < 0 || baseEpoch >= Number.MAX_SAFE_INTEGER) {
      status('This conversation can’t create another home route.');
      return;
    }
    const epoch = baseEpoch + 1;
    const req = {
      action: 'propose', memberId: myId(), peerPublicKey: peer.identity.public_key, peerFingerprint: peer.identity.fingerprint,
      peerLabel: c.name.slice(0, 80), pairId: peer.pair_id, canonicalServerPin: ownPin(), canonicalChannelId: c.channel_id, epoch,
    };
    await act(button, async () => {
      const s = await d.signDmRoute(req);
      if (s.pairId !== req.pairId || s.canonicalServerPin !== req.canonicalServerPin || !Number.isSafeInteger(s.epoch) || s.epoch < epoch || s.canonicalChannelId !== c.channel_id) throw new Error('The signed answer didn’t match this conversation. Nothing was sent.');
      routes.set(c.channel_id, { ...(r || {}), channel_id: c.channel_id, pending_proposal: await call({ op: 'propose_route', channel_id: c.channel_id, canonical_server_pin: req.canonicalServerPin, canonical_channel_id: c.channel_id, epoch: s.epoch, signature: s.signature }) });
      await show(c);
      changed();
    });
  }
  async function accept(button, c) {
    if (unsure.has(c.channel_id)) return;
    const d = signer(), peer = peers.get(c.channel_id), r = routes.get(c.channel_id), p = r?.pending_proposal;
    const problem = checkProposal(p, { ownPin: ownPin(), channelId: c.channel_id, peerKey: peer?.identity?.public_key, pairId: peer?.pair_id, myId: myId() });
    if (problem) { status(problem); return; }
    if (!d) return;
    await act(button, async () => {
      const s = await d.signDmRoute({
        action: 'accept', memberId: myId(), peerPublicKey: peer.identity.public_key, peerFingerprint: peer.identity.fingerprint,
        peerLabel: c.name.slice(0, 80), pairId: p.pair_id, canonicalServerPin: p.canonical_server_pin, canonicalChannelId: p.canonical_channel_id,
        epoch: p.epoch, proposerSignature: p.proposer_signature,
      });
      if (s.pairId !== p.pair_id || s.canonicalServerPin !== p.canonical_server_pin || s.canonicalChannelId !== p.canonical_channel_id || s.epoch !== p.epoch) throw new Error('The signed answer didn’t match this conversation. Nothing was sent.');
      routes.set(c.channel_id, await call({ op: 'accept_route', channel_id: c.channel_id, signature: s.signature }));
      changed();
      status('This is now your home conversation with ' + c.name + '.');
    });
  }
  async function decline(button, c, mine) {
    if (unsure.has(c.channel_id)) return;
    await act(button, async () => {
      await call({ op: 'decline_route', channel_id: c.channel_id });
      await show(c);
      changed();
      status(mine ? 'Suggestion withdrawn.' : 'Suggestion declined.');
    });
  }
  async function stop(button, c, home) {
    if (unsure.has(c.channel_id)) return;
    if (!(await ask({
      title: home ? 'Stop using this as home?' : 'Write here again?',
      text: home
        ? 'New messages stay in each server’s own conversation until you both choose a home again. Earlier conversations elsewhere stay read-only until they’re changed there.'
        : 'This conversation becomes writable on ' + serverName() + ' only. The home conversation stays as it is, so messages may end up in two places.',
      confirm: home ? 'Stop' : 'Write here', danger: true,
    }))) return;
    await act(button, async () => {
      routes.set(c.channel_id, await call({ op: 'clear_route', channel_id: c.channel_id }));
      changed();
    });
  }
  async function copyRoute(button, route) {
    try {
      await navigator.clipboard.writeText(JSON.stringify(route));
      status('Route copied. Paste it in this conversation on your other server.');
    } catch { status('Couldn’t copy. Check clipboard permission and try again.'); }
  }
  async function copyId(fingerprint) {
    try { await navigator.clipboard.writeText(fingerprint); status('Full Noise ID copied.'); }
    catch { status('Couldn’t copy. Check clipboard permission and try again.'); }
  }
  async function applyRoute(button, c) {
    if (unsure.has(c.channel_id)) return;
    const text = await ask({
      title: 'Use a home route',
      text: 'Paste the route copied from your home conversation with ' + c.name + '. You’ll see where it leads before anything changes.',
      confirm: 'Continue', input: true,
    });
    if (text == null) return;
    const parsed = parseRoute(text);
    if (parsed.error) { status(parsed.error); return; }
    const r = routes.get(c.channel_id), peer = peers.get(c.channel_id);
    const mine = identity?.bound ? identity.identity : null;
    const keys = mine?.public_key && peer?.identity?.public_key ? [mine.public_key, peer.identity.public_key] : null;
    const problem = checkRoute(parsed.route, { pairId: peer?.pair_id, ownPin: ownPin(), channelId: c.channel_id, lastEpoch: r?.last_epoch || 0, keys });
    if (problem) { status(problem); return; }
    // Where new messages go and whose agreement it is, before it applies.
    const route = parsed.route, here = route.canonical_server_pin === ownPin();
    const name = here ? serverName() : homeName(route.canonical_server_pin);
    const where = here ? 'this conversation on ' + serverName()
      : name ? name + ', a server with key ' + shortPin(route.canonical_server_pin)
      : 'a server with key ' + shortPin(route.canonical_server_pin);
    const ids = mine?.fingerprint && peer?.identity?.fingerprint
      ? ' Agreed by your Noise ID ' + shortNoiseId(mine.fingerprint) + ' and ' + c.name + '’s ' + shortNoiseId(peer.identity.fingerprint) + '.' : '';
    if (!(await ask({
      title: here ? 'Keep new messages here?' : 'Continue on ' + (name || 'another server') + '?',
      text: 'New messages with ' + c.name + ' continue in ' + where + '.' + ids
        + (here ? '' : ' This conversation on ' + serverName() + ' becomes read-only. Nothing moves.'),
      confirm: 'Use route',
    }))) return;
    await act(button, async () => {
      routes.set(c.channel_id, await call({ op: 'apply_route', channel_id: c.channel_id, route: parsed.route }));
      changed();
      status('New messages now continue in your home conversation.');
    });
  }

  // One small dialog for every question (safe action first, focus on it).
  function ask({ title, text, confirm, danger = false, input = false }) {
    let dialog = $('dm-route-dialog');
    if (!dialog) {
      dialog = document.createElement('dialog');
      dialog.id = 'dm-route-dialog';
      dialog.className = 'delete-dialog dm-route-dialog';
      dialog.setAttribute('aria-labelledby', 'dm-route-dialog-title');
      dialog.setAttribute('aria-describedby', 'dm-route-dialog-text');
      document.body.append(dialog);
    }
    const opener = document.activeElement;
    const heading = element('h2', title); heading.id = 'dm-route-dialog-title';
    const lead = element('p', text, 'delete-lead'); lead.id = 'dm-route-dialog-text';
    const field = input ? document.createElement('textarea') : null;
    if (field) { field.rows = 4; field.spellcheck = false; field.className = 'dm-route-paste'; field.setAttribute('aria-label', 'Home route'); }
    const cancel = element('button', 'Cancel'); cancel.type = 'button';
    const ok = element('button', confirm, danger ? 'is-danger' : 'btn-accent'); ok.type = 'button';
    const actions = element('div', '', 'dialog-actions'); actions.append(cancel, ok);
    dialog.replaceChildren(heading, lead, ...(field ? [field] : []), actions);
    return new Promise((resolve) => {
      let answer = null;
      cancel.onclick = () => dialog.close();
      ok.onclick = () => { answer = field ? field.value : true; dialog.close(); };
      dialog.addEventListener('close', () => {
        if (field) field.value = '';
        if (opener?.isConnected) opener.focus({ preventScroll: true });
        resolve(field ? answer : answer === true);
      }, { once: true });
      dialog.showModal();
      (field || cancel).focus();
    });
  }

  // ---------------------------------------------------------- drawing
  // `write`: signs or changes something on the host (off while unsure).
  const button = (label, onclick, primary = false, write = true) => {
    const b = element('button', label, primary ? 'btn btn-accent' : 'chrome-btn');
    b.type = 'button';
    b.disabled = busy || (write && !!current && unsure.has(current.channel_id));
    b.dataset.key = label;
    b.onclick = () => onclick(b);
    return b;
  };
  // Draws `box` again only when what it shows changed, and keeps keyboard
  // focus on the same control (its data-key), or the first control left
  // when that one went, so a refresh or a finished action never drops
  // focus to the page.
  const drawn = new WeakMap(); // box → what it shows (sig)
  function redraw(box, sig, nodes) {
    if (!box.hidden && drawn.get(box) === sig) return;
    const active = document.activeElement;
    const inside = !!active && active !== box && !!box.contains?.(active);
    const returning = refocus && (!refocus.origin || refocus.origin === box) && (!active || active === document.body);
    const key = inside ? active.dataset?.key || null : (returning ? refocus.key : null);
    box.replaceChildren(...nodes());
    drawn.set(box, sig);
    box.hidden = false;
    if (!inside && !key) return;
    const controls = [...(box.querySelectorAll?.('button, select') || [])].filter((n) => !n.disabled);
    const next = controls.find((n) => n.dataset.key === key) || controls[0];
    if (next) next.focus({ preventScroll: true });
    else if (inside && !busy) restFocus()?.focus({ preventScroll: true });
  }
  function clear(box) {
    const active = document.activeElement;
    const inside = !!active && !box.hidden && !!box.contains?.(active);
    box.hidden = true;
    box.replaceChildren();
    drawn.delete(box);
    if (inside) restFocus()?.focus({ preventScroll: true });
  }
  const signNote = (what) => element('small', what + (mac
    ? ' needs a signed-in account in an updated Noise app.'
    : ' needs the Noise app. You can still read and send here.'), 'dm-route-note');

  function banner() {
    const box = $('dm-route');
    if (!box) return;
    const c = current;
    if (!c || locked() || !supported) { clear(box); return; }
    const v = viewOf(c);
    const can = !!signer();
    if (v.kind === 'off' || v.kind === 'none') { clear(box); return; }
    const servers = v.kind === 'earlier' ? (shell().otherServers?.() || []).map((s) => [s.origin, s.name]) : [];
    const sig = JSON.stringify([c.channel_id, c.name, serverName(), v, can, busy, unsure.has(c.channel_id), servers, v.route ? homeOrigin(v.route.canonical_server_pin) : null]);
    box.dataset.kind = v.kind;
    redraw(box, sig, () => bannerNodes(c, v, can));
  }
  function bannerNodes(c, v, can) {
    const text = element('p', '', 'dm-route-text');
    const actions = element('div', '', 'dm-route-actions');
    let note = null;
    switch (v.kind) {
      case 'home':
        text.append(element('strong', 'Home conversation'), document.createTextNode(' New messages from both of you continue here.'));
        actions.append(button('Copy route', (b) => copyRoute(b, v.route), false, false), button('Stop', (b) => stop(b, c, true)));
        break;
      case 'earlier': {
        const name = homeName(v.route.canonical_server_pin);
        text.append(element('strong', 'Earlier conversation'), document.createTextNode(' Read-only. ' + (name
          ? 'New messages continue on ' + name + '.'
          : 'New messages continue on a server with key ' + shortPin(v.route.canonical_server_pin) + '.')));
        if (name) actions.append(button('Open home', () => openHome(v.route), true, false), button('Change server…', () => changeHome(v.route), false, false));
        else actions.append(chooseHome(v.route, c));
        actions.append(button('Write here', (b) => stop(b, c, false)));
        break;
      }
      case 'asked':
        text.append(element('strong', c.name), document.createTextNode(' suggests continuing new messages here on ' + serverName() + '.'));
        actions.append(button('Decline', (b) => decline(b, c, false)));
        if (can) actions.append(button('Agree…', (b) => accept(b, c), true));
        else note = signNote('Agreeing');
        break;
      case 'waiting':
        text.append(element('strong', 'Home conversation'), document.createTextNode(' Available once you’ve both messaged.'));
        break;
      case 'sent':
        text.append(document.createTextNode('Waiting for ' + c.name + ' to agree that this is your home conversation.'));
        actions.append(button('Withdraw', (b) => decline(b, c, true)));
        break;
      case 'ready':
      case 'stopped':
        if (v.kind === 'stopped') text.append(element('strong', 'No home conversation'), document.createTextNode(' New messages stay on ' + serverName() + '.'));
        else text.append(document.createTextNode('You both have a Noise ID here. Choose one home conversation for new messages.'));
        if (v.kind === 'ready' || v.linked) {
          if (can) actions.append(button('Make this home…', (b) => propose(b, c), true));
          actions.append(button('Paste route…', (b) => applyRoute(b, c)));
          if (!can) note = signNote('Choosing a home');
        }
        break;
    }
    if (unsure.has(c.channel_id)) note = element('small', 'Couldn’t check this conversation with ' + serverName() + ' just now. Its actions return when the server answers.', 'dm-route-note');
    return [text, actions, ...(note ? [note] : [])];
  }

  // Which of this device's servers is home: the person's choice, kept on
  // this device. The page there checks the key before showing anything.
  function chooseHome(route, c) {
    const servers = shell().otherServers?.() || [];
    if (!servers.length) {
      const hint = element('small', 'Add that server to Noise to open it from here.', 'dm-route-note');
      return hint;
    }
    const pick = document.createElement('select');
    pick.className = 'dm-route-pick';
    pick.dataset.key = 'home-pick';
    pick.disabled = busy;
    pick.setAttribute('aria-label', 'Which of your servers is home');
    pick.append(new Option('Which server is home?', ''), ...servers.map((s) => new Option(s.name, s.origin)));
    // Choosing acts only on the button: arrow keys on a closed select commit
    // each step in the app, so a change alone must not open a question.
    const go = button('Use server…', async () => {
      if (!pick.value || busy) return;
      // Asked first; cancelled, nothing is kept and the choice stays offered.
      if (!(await confirmHome(route, c, pick.value))) pick.focus({ preventScroll: true });
    }, false, false);
    go.dataset.key = 'home-use';
    go.disabled = busy || !pick.value;
    pick.onchange = () => { go.disabled = busy || !pick.value; };
    const group = element('span', '', 'dm-route-actions');
    group.append(pick, go);
    return group;
  }

  // Settings › Profile: your Noise ID on this server.
  function card() {
    const box = $('noise-id-card');
    if (!box) return;
    if (!supported || locked() || !identity) { box.hidden = true; drawn.delete(box); return; }
    const d = signer();
    redraw(box, JSON.stringify([identity, signerLocal, !!d, busy, serverName()]), () => cardNodes(d));
  }
  function cardNodes(d) {
    const title = element('h3', 'Noise ID', 'card-t');
    title.title = 'Your nickname stays separate on each server.';
    const parts = [title];
    const proof = identity.bound ? identity.identity : null;
    if (proof) {
      const row = element('div', '', 'noise-id-row');
      const code = element('span', shortNoiseId(proof.fingerprint), 'noise-id-short mono');
      code.title = proof.fingerprint;
      row.append(element('span', 'Linked', 'noise-id-state'), code, button('Copy full ID', () => copyId(proof.fingerprint)));
      parts.push(row, element('p', 'People you’ve exchanged direct messages with on ' + serverName() + ' can compare it across servers.', 'media-hint'));
      const stale = d && signerLocal && signerLocal.bound && signerLocal.fingerprint && signerLocal.fingerprint !== proof.fingerprint;
      const unsigned = d && signerLocal && !signerLocal.bound;
      if (stale) parts.push(element('p', `This ${computer} has a different Noise ID than the one linked here. Link again to use this ${computer}’s ID. Home conversations tied to the old one stop.`, 'media-hint noise-id-warn'));
      else if (unsigned) parts.push(element('p', `This ${computer} hasn’t confirmed this link. Confirm on this ${computer} to choose home conversations from here. If this ${computer} has a different Noise ID, you’ll be asked before anything is replaced.`, 'media-hint'));
      const actions = element('div', '', 'noise-id-actions');
      if (stale) actions.append(button(`Link this ${computer}’s ID…`, (b) => link(b)));
      else if (unsigned) actions.append(button(`Confirm on this ${computer}…`, (b) => link(b)));
      actions.append(button('Unlink', (b) => unlink(b)));
      parts.push(actions);
    } else {
      if (d) {
        parts.push(element('p', 'People you message on ' + serverName() + ' and servers you link can recognise your account across servers.', 'media-hint noise-id-warn'));
        const actions = element('div', '', 'noise-id-actions');
        actions.append(button('Link Noise ID…', (b) => link(b), true));
        parts.push(actions);
      } else {
        const message = !mac ? 'Link in the Noise app.' : me()?.username
          ? 'Update Noise for Mac to link your ID.' : 'Create an account to link a Noise ID.';
        const hint = element('p', message, 'media-hint');
        hint.title = 'This device can still read, switch and send in home conversations.';
        parts.push(hint);
      }
    }
    return parts;
  }

  // The member card of someone you have a DM with: their Noise ID, if they
  // linked it here.
  function memberSection(memberId) {
    if (!supported || locked()) return null;
    if (![...peers.values()].some((peer) => peer?.peer_id === memberId)) lookPeer(memberId);
    for (const [id, peer] of peers) {
      if (peer?.peer_id !== memberId || !peer.identity?.fingerprint || unsure.has(id)) continue;
      const box = element('div', '', 'member-card-section noise-id-member');
      const row = element('div', '', 'noise-id-row');
      const code = element('span', shortNoiseId(peer.identity.fingerprint), 'noise-id-short mono');
      code.title = peer.identity.fingerprint;
      const copy = element('button', 'Copy full ID', 'chrome-btn');
      copy.type = 'button';
      copy.onclick = () => copyId(peer.identity.fingerprint);
      row.append(code, copy);
      box.append(element('h4', 'Noise ID'), row);
      return box;
    }
    return null;
  }
  // A contact's Noise ID for their member card, read once from your DM with
  // them here (the host answers only for a qualifying DM, W118), whether or
  // not that DM was opened this session.
  function lookPeer(memberId) {
    const dm = dmWith(memberId);
    const id = dm?.channel_id;
    if (!safeId(id) || looked.has(id) || peers.has(id)) return;
    looked.add(id);
    const gen = generation;
    call({ op: 'peer_identity', channel_id: id }).then((peer) => {
      if (gen !== generation || !peer || peers.has(id)) return;
      peers.set(id, peer);
      if (peer.identity?.fingerprint) profileChanged();
    }).catch(() => {});
  }
  const memberSig = (memberId) => {
    for (const [id, peer] of peers) if (peer?.peer_id === memberId) return unsure.has(id) ? '' : peer.identity?.fingerprint || '';
    return '';
  };

  function render() { banner(); card(); }

  return { reset, load, show, event, chat, sendRefused, sendBlocked, inboxContext, signature, memberSection, memberSig, arrive, resolveArrival, render };
}
