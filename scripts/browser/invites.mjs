// Invite page and first arrival check (UX work package 11, mockup `invite`).
// Runs against the real host with opt-in proxy fixtures for selected states.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/invites.mjs [--binary path] [--shots]
//
// Covers: the valid card (inviter, server, stats, name, avatar, join, saved
// note, sign-in link, trust label) with and without the extended fields; the
// six states (expired, used up, revoked, unknown, unreachable with Try again,
// key mismatch) plus a malformed link; a link used up between preview and
// join; keyboard paths and 2 px focus rings; 44 px targets on a phone; the
// three viewports (1440 × 900, 820 × 560, 390 × 844); the sign-in and
// pasted-link paths; and first arrival (#general, "Say hi", no call or mic,
// the joined row, the avatar, the Windows app suggestion once).
import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import { randomBytes } from 'node:crypto';
import { withLocalRead } from '../../src/browser/chat.mjs';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, retryingApi, wait } from './util.mjs';

const arg = (name) => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : undefined; };

let checks = 0;
const check = (cond, message, detail) => {
  checks++;
  assert.ok(cond, message + (detail === undefined ? '' : ': ' + JSON.stringify(detail)));
};
const { until, waitFor } = poller(100);
const shotDir = process.argv.includes('--shots') ? new URL('../../docs/ux-hillclimb/impl-shots/', import.meta.url) : null;
if (shotDir) await mkdir(shotDir, { recursive: true });
const VIEWPORTS = {
  desktop: { width: 1440, height: 900, mobile: false },
  compact: { width: 820, height: 560, mobile: false },
  phone: { width: 390, height: 844, mobile: true },
};
const layoutNames = { desktop: 'wide', compact: 'compact', phone: 'phone' };
const viewportNames = new WeakMap();
async function layoutReady(b) {
  const name = viewportNames.get(b);
  await waitFor(b, 'applied ' + name + ' layout', `innerWidth === ${VIEWPORTS[name].width} && document.body.dataset.layout === '${layoutNames[name]}'`);
}
async function capture(b, state, name) {
  if (!shotDir) return;
  const { width, height } = VIEWPORTS[name];
  const { data } = await b.send('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width, height, scale: 1 } });
  await writeFile(new URL('wp11-' + state + '-' + width + 'x' + height + '.png', shotDir), Buffer.from(data, 'base64'));
}
async function viewport(b, name) {
  viewportNames.set(b, name);
  const v = VIEWPORTS[name];
  await b.send('Emulation.setDeviceMetricsOverride', { width: v.width, height: v.height, deviceScaleFactor: 1, mobile: v.mobile });
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: v.mobile, maxTouchPoints: 5 });
  if (await b.evaluate("!!document.querySelector('#inv-card')")) await layoutReady(b);
}
async function key(b, k, { shift = false } = {}) {
  const map = {
    Tab: { key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 },
    Enter: { key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' },
    Space: { key: ' ', code: 'Space', windowsVirtualKeyCode: 32, text: ' ' },
  }[k];
  const modifiers = shift ? 8 : 0;
  await b.send('Input.dispatchKeyEvent', { type: 'keyDown', modifiers, ...map });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', modifiers, ...map, text: undefined });
  await wait(60);
}
// The focused element, with what a keyboard user sees of it.
const focusInfo = `(() => { const el = document.activeElement; const s = getComputedStyle(el);
  return { id: el.id, cls: el.className?.baseVal ?? el.className, portrait: el.dataset?.portrait ?? null, text: el.textContent.trim(),
    ring: el.matches(':focus-visible') && s.outlineStyle === 'solid' && s.outlineWidth === '2px', offset: s.outlineOffset }; })()`;

installCleanup();
const binary = arg('--binary');
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, inviteFixture: true, binary, log: () => {} });
const browsers = [];
const hostApi = retryingApi(h);
const link = (token, pin = h.pin) => h.origin + '/client/#' + pin + '.' + token;
const host = new URL(h.origin).host;
const key4 = h.pin.slice(0, 4) + '…' + h.pin.slice(-4);
const version = (await hostApi('jamie', 'account', { op: 'whoami' })).server_version;

try {
  // ---- invites in every state (made by Mara, as in the mockup)
  const valid = h.fixtureInvite;
  const expired = (await h.invite('mara', { expiresIn: 2 })).invite;
  const usedUp = (await h.invite('mara', { maxUses: 1 })).invite;
  await hostApi(null, 'account', { op: 'join', invite: usedUp, join_secret: randomBytes(32).toString('base64url'), display_name: 'Filler' });
  const revoked = await h.invite('mara', { maxUses: 3 });
  await hostApi('mara', 'account', { op: 'revoke_invite', invite_id: revoked.invite_id });
  const unknown = randomBytes(32).toString('base64url');
  const wrongPin = (h.pin[0] === 'a' ? 'b' : 'a') + h.pin.slice(1);
  await wait(2500); // `expired` runs out
  const members = (await hostApi('jamie', 'account', { op: 'list_members' })).members.length;

  const STATES = {
    expired: { url: link(expired), title: 'Invite expired', body: /^It expired on .+\. Ask the person who sent it for a new link\.$/, tone: 'warn', vf: 'ok' },
    exhausted: { url: link(usedUp), title: 'Invite used up', body: /^Its one use is taken\. Ask the person who sent it for a new link\.$/, tone: 'warn', vf: 'ok' },
    revoked: { url: link(revoked.invite), title: 'Invite turned off', body: /^The person who sent it or a moderator revoked this link\.$/, tone: 'warn', vf: 'ok' },
    unknown: { url: link(unknown), title: 'Invite not recognised', body: new RegExp('^' + host.replace(/\./g, '\\.') + ' doesn’t know this code\\. Check the whole link was copied\\.$'), tone: 'plain', vf: 'ok' },
    malformed: { url: h.origin + '/client/#' + h.pin + '.short', state: 'unknown', title: 'Invite not recognised', body: /Check the whole link was copied\.$/, tone: 'plain', vf: '' },
    unreachable: { url: link(valid), down: true, title: 'Server not reachable', body: /didn’t answer\. It may be offline or blocked on this network\.$/, tone: 'plain', vf: '', retry: true },
    mismatch: { url: link(valid, wrongPin), title: 'Not the server this invite is for', body: /^The address answered with a different server key\. Don’t enter anything; tell the person who sent it\.$/, tone: 'danger', vf: 'bad' },
  };

  const open = async (label, vp) => {
    // Each scenario starts with a fresh profile. Release earlier Chromium
    // instances before starting the next one, except the paired ban check.
    if (label !== 'ban-b') for (const previous of browsers.splice(0)) await previous.close();
    const b = await launchBrowser({ label: 'invites-' + label, disableGpu: true });
    browsers.push(b);
    await b.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    await viewport(b, vp);
    // Count microphone requests and join requests the page makes.
    await b.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `window.micRequests = 0; window.joinRequests = 0;
        const gum = navigator.mediaDevices?.getUserMedia?.bind(navigator.mediaDevices);
        if (gum) navigator.mediaDevices.getUserMedia = (...a) => { window.micRequests++; return gum(...a); };
        const realFetch = window.fetch.bind(window);
        window.joinBodies = [];
        window.fetch = (url, init) => { try { const c = JSON.parse(init?.body)?.request?.command; if (c?.op === 'join') { window.joinRequests++; window.joinBodies.push(c); } } catch {} return realFetch(url, init); };`,
    });
    return b;
  };
  const visit = async (b, url) => {
    await b.navigate('about:blank');
    await b.navigate(url);
    await waitFor(b, 'invite page', `!${q('#invite')}.hidden && ${q('#inv-card')}.dataset.state !== 'loading' && document.fonts.status === 'loaded' && [...document.images].every((i) => i.complete)`);
    await layoutReady(b);
    check(await b.evaluate("location.hash === ''"), 'the invite secret leaves the address bar');
    check(await b.evaluate(`${q('#entry')}.hidden && ${q('#panes')}.hidden`), 'only the invite page shows');
  };
  // Layout at a viewport: no sideways scroll; the card fits or scrolls from its top.
  const layout = async (b, vp) => {
    const g = await b.evaluate(`(() => { const c = ${q('#inv-card')}.getBoundingClientRect(), p = ${q('#invite')};
      return { left: c.left, right: c.right, top: c.top, width: c.width, scrollW: document.scrollingElement.scrollWidth, innerW: innerWidth,
        pageScroll: p.scrollHeight > p.clientHeight, pageH: p.scrollHeight, viewH: p.clientHeight, clientW: p.clientWidth }; })()`);
    check(g.scrollW <= g.innerW, vp + ': no sideways scrolling', g);
    check(g.top >= 0, vp + ': the card starts inside the page', g);
    if (vp === 'phone') check(g.left >= 8 && g.innerW - g.right >= 8, 'phone: the card keeps a margin', g);
    else {
      check(Math.round(g.width) === 460, vp + ': the card is 460 px wide', g);
      check(Math.abs(g.left - (g.clientW - g.right)) <= 1, vp + ': the card is centred (beside a scrollbar when it scrolls)', g);
    }
    return g;
  };
  const targets = async (b, label) => {
    const small = await b.evaluate(`[...${q('#invite')}.querySelectorAll('button, a, input:not([type=file])')].filter((el) => el.checkVisibility())
      .map((el) => { const r = el.getBoundingClientRect(); return { id: el.id || el.dataset.portrait || el.textContent.trim(), w: Math.round(r.width), h: Math.round(r.height) }; })
      .filter((r) => r.w < 44 || r.h < 44)`);
    check(small.length === 0, label + ': every control on a phone is at least 44 × 44', small);
  };

  // Check the host's token bucket while it is full, before any browser previews.
  for (let i = 0; i < 10; i++) await hostApi(null, 'account', { op: 'preview_invite', invite: valid });
  await assert.rejects(hostApi(null, 'account', { op: 'preview_invite', invite: valid }), /rate_limited/);
  check(true, 'the eleventh rapid preview is rate limited');
  // The bucket refills one token every two seconds; also pace previews generated
  // internally by the client (retry, paste, and the join race).
  h.fixtures.previewPaceMs = 2100;
  await wait(2100);

  // ---- the valid card and every state at the three sizes
  const b = await open('states', 'desktop');
  const referenceRows = {};
  const rowBox = `row => ({ height: row.offsetHeight, padding: getComputedStyle(row).padding, lineHeight: getComputedStyle(row).lineHeight })`;
  await b.navigate(new URL('../../docs/ux-hillclimb/mockup.html?bare#invite', import.meta.url).href);
  await b.evaluate("show('invite'); document.fonts.ready.then(() => true)");
  for (const vp of Object.keys(VIEWPORTS)) {
    await viewport(b, vp);
    referenceRows[vp] = await b.evaluate(`(${rowBox})(document.querySelector('.ifirst .ev'))`);
    // rc.8: an unboxed line (owner feedback), 4 px above and below.
    check(referenceRows[vp].height === 27 && referenceRows[vp].padding === '4px 0px', vp + ': mockup row height and padding', referenceRows[vp]);
  }
  await visit(b, link(valid));
  for (const vp of Object.keys(VIEWPORTS)) {
    await viewport(b, vp);
    const v = await b.evaluate(`({
      state: ${q('#inv-card')}.dataset.state, mark: ${q('#inv-mark')}.textContent, by: ${q('#inv-by')}.textContent,
      byAvatar: !!${q('#inv-by-avatar img')}, title: ${q('#inv-title')}.textContent,
      stats: [...document.querySelectorAll('#inv-stats li')].map((li) => li.dataset.tone + ':' + li.textContent),
      label: ${q('label[for=inv-name]')}.textContent, placeholder: ${q('#inv-name')}.placeholder, value: ${q('#inv-name')}.value,
      help: ${q('#inv-name-help')}.textContent, legend: ${q('#inv-form legend')}.textContent.replace(/\\s+/g, ' ').trim(),
      portraits: document.querySelectorAll('#inv-pick [data-portrait]').length, upload: ${q('#inv-upload')}.getAttribute('aria-label'),
      go: ${q('#inv-go')}.textContent, goDisabled: ${q('#inv-go')}.getAttribute('aria-disabled'), hint: ${q('#inv-hint')}.checkVisibility() && ${q('#inv-hint')}.textContent,
      saved: ${q('#inv-saved')}.textContent, alt: ${q('#inv-form .alt')}.textContent, stateHidden: ${q('#inv-state')}.hidden,
      vf: ${q('#inv-vf')}.textContent, vfMark: ${q('#inv-vf')}.dataset.mark, host: ${q('#inv-host')}.textContent, terms: ${q('#inv-terms')}.textContent,
      vfFont: getComputedStyle(${q('#inv-vf')}).fontFamily, dtFont: getComputedStyle(${q('#inv-host')}).fontFamily })`);
    const expect = {
      state: 'valid', mark: 'AH', by: 'Mara invited you to join', byAvatar: true, title: 'After Hours',
      stats: ['online:4 online', 'members:' + members + ' members'],
      label: 'Your name', placeholder: 'What should people call you?', value: '',
      help: 'Shown to people in After Hours. Change it any time.', legend: 'Avatar optional', portraits: 4, upload: 'Upload an image',
      go: 'Join as a guest', goDisabled: 'true', hint: 'Enter a name to join',
      saved: 'Your guest identity is saved in this browser. Set a password later to use it on other devices.',
      alt: 'Have an account here? Sign in to After Hours', stateHidden: true,
      vf: 'Server key matches this invite', vfMark: 'ok', host: host + ' · Noise ' + version + ' · key ' + key4, terms: 'invite expires in 6 days · 5 uses left',
    };
    for (const [k, want] of Object.entries(expect)) check(JSON.stringify(v[k]) === JSON.stringify(want), vp + ': valid card ' + k, { got: v[k], want });
    check(/JetBrains Mono/.test(v.dtFont) && /Figtree/.test(v.vfFont), vp + ': trust details in mono, verification in the UI font', [v.vfFont, v.dtFont]);
    const g = await layout(b, vp);
    if (vp === 'compact') {
      check(g.pageScroll, 'compact: the taller card scrolls', g);
      await b.evaluate(`${q('#invite')}.scrollTop = 1e6`);
      check(await b.evaluate(`${q('#inv-terms')}.getBoundingClientRect().bottom <= innerHeight`), 'compact: the trust label is reachable by scrolling');
      await b.evaluate(`${q('#invite')}.scrollTop = 0`);
    }
    if (vp === 'phone') await targets(b, 'phone valid card');
    await capture(b, 'valid', vp);
  }
  for (const [name, s] of Object.entries(STATES)) {
    h.fixtures.previewDown = !!s.down;
    await visit(b, s.url);
    h.fixtures.previewDown = false;
    for (const vp of Object.keys(VIEWPORTS)) {
      await viewport(b, vp);
      const got = await b.evaluate(`({ state: ${q('#inv-card')}.dataset.state, title: ${q('#inv-state-title')}.textContent, body: ${q('#inv-state-body')}.textContent,
        tone: ${q('#inv-state')}.dataset.tone, form: ${q('#inv-form')}.hidden, shown: !${q('#inv-state')}.hidden, retry: !${q('#inv-retry')}.hidden,
        vf: ${q('#inv-vf')}.hidden ? '' : ${q('#inv-vf')}.dataset.mark, vfText: ${q('#inv-vf')}.textContent, host: ${q('#inv-host')}.textContent,
        terms: ${q('#inv-terms')}.hidden, stats: ${q('#inv-stats')}.hidden, title2: ${q('#inv-title')}.textContent, by: ${q('#inv-by')}.hidden })`);
      const label = vp + ' ' + name;
      check(got.state === (s.state || name), label + ': state', got.state);
      check(got.shown && got.form, label + ': the state replaces the join section', got);
      check(got.title === s.title, label + ': title', got.title);
      check(s.body.test(got.body), label + ': next step', got.body);
      check(got.tone === s.tone, label + ': tone', got.tone);
      check(got.retry === !!s.retry, label + ': Try again only when unreachable', got.retry);
      check(got.vf === s.vf, label + ': trust label', got);
      check(await b.evaluate(`${q('#inv-recover')}.hidden === ${s.vf !== 'ok'}`), label + ': recovery actions only after a matching key');
      check(got.terms && got.stats, label + ': no terms or presence for a link that cannot be used', got);
      // Privacy: a link that cannot be used shows nothing about the server.
      check(got.title2 === host && got.by, label + ': only the address is named', got);
      if (name === 'mismatch') check(got.host === host + ' · expected key ' + wrongPin.slice(0, 4) + '…' + wrongPin.slice(-4) && got.vfText === 'Server key doesn’t match this invite', 'mismatch: says which key was expected', got);
      if (name === 'unreachable') {
        check(await b.evaluate(`document.activeElement === ${q('#inv-retry')}`), label + ': focus on Try again');
        if (vp === 'phone') await targets(b, 'phone unreachable');
      }
      await layout(b, vp);
      check(await b.evaluate(`document.activeElement.id === '${s.retry ? 'inv-retry' : 'inv-state-title'}'`), label + ': focus stays on the state');
      // Final review 2: the focused heading draws no ring (the mockup has none).
      if (!s.retry) check(await b.evaluate(`getComputedStyle(${q('#inv-state-title')}).outlineStyle === 'none'`), label + ': the focused heading draws no outline');
      await capture(b, name, vp);
    }
  }
  check(b.pageErrors.length === 0, 'states: no page errors', b.pageErrors);
  await visit(b, link(expired));
  await b.evaluate(`${q('#inv-account')}.click()`);
  check(await b.evaluate(`document.activeElement === ${q('#username')} && ${q('#entry-host')}.textContent === location.host && ${q('#entry-note')}.textContent.includes('key matches')`), 'expired invite offers verified sign-in');
  await b.evaluate(`${q('#entry-mode')}.click(); ${q('#inv-replace')}.click()`);
  check(await b.evaluate(`document.activeElement === ${q('#invite-link')} && !${q('#invite-link')}.value`), 'replacement opens a clean link field');

  h.fixtures.previewCounts = { online: 5, live_streams: 1 };
  await visit(b, link(valid));
  check(JSON.stringify(await b.evaluate("[...document.querySelectorAll('#inv-stats li')].map((li) => li.textContent)")) === JSON.stringify(['5 online', members + ' members', '1 stream live']), 'explicit mockup counts render a live stream');
  h.fixtures.previewCounts = null;

  // ---- an older host: no extended fields
  {
    const b = await open('legacy', 'desktop');
    h.fixtures.legacyPreview = true;
    await visit(b, link(valid));
    const v = await b.evaluate(`({ title: ${q('#inv-title')}.textContent, by: ${q('#inv-by')}.textContent, byAvatar: !${q('#inv-by-avatar')}.hidden,
      stats: ${q('#inv-stats')}.hidden, mark: ${q('#inv-mark svg')} != null, help: ${q('#inv-name-help')}.textContent, alt: ${q('#inv-form .alt')}.textContent,
      vf: ${q('#inv-vf')}.textContent, host: ${q('#inv-host')}.textContent, terms: ${q('#inv-terms')}.textContent })`);
    check(v.title === host && v.by === 'You’re invited to join' && !v.byAvatar && v.stats && v.mark, 'older host: the address, no inviter or presence', v);
    check(v.help === 'Shown to people in this server. Change it any time.' && v.alt === 'Have an account here? Sign in to this server', 'older host: neutral copy', v);
    check(v.vf === 'Server key matches this invite' && v.host === host + ' · key ' + key4 && v.terms === 'invite expires in 6 days · 5 uses left', 'older host: trust label from the link and the basic preview', v);

    await visit(b, link(usedUp));
    check(await b.evaluate(`${q('#inv-state-body')}.textContent`) === 'All its uses are taken. Ask the person who sent it for a new link.', 'older host: used up reads without the use count', await b.evaluate(`${q('#inv-state-body')}.textContent`));
    h.fixtures.legacyPreview = false;
    check(b.pageErrors.length === 0, 'older host: no page errors', b.pageErrors);
  }

  // ---- sign-in and pasted-link paths
  {
    const b = await open('paths', 'desktop');
    await visit(b, link(valid));
    await b.evaluate(`${q('#inv-signin')}.focus()`);
    await key(b, 'Enter');
    await waitFor(b, 'sign-in form', `!${q('#entry')}.hidden && ${q('#invite')}.hidden && !${q('#account-fields')}.hidden`);
    check(await b.evaluate(`document.activeElement === ${q('#username')} && ${q('#entry-mode')}.textContent === 'Back to the invite'`), 'Sign in to After Hours opens the account form, focused, with a way back');
    check(await b.evaluate(`${q('#entry-name')}.textContent === 'After Hours' && ${q('#entry-host')}.textContent === location.host`), 'the account form names the verified server and its address');
    await b.evaluate(`${q('#entry-mode')}.click()`);
    await waitFor(b, 'back on the invite', `!${q('#invite')}.hidden && ${q('#entry')}.hidden`);
    check(await b.evaluate(`document.activeElement === ${q('#inv-name')}`), 'back on the invite, the name field has focus');
    // A pasted link opens the same page; a foreign one is refused on the form.
    await b.navigate('about:blank');
    await b.navigate(h.origin + '/client/');
    await waitFor(b, 'sign-in page', `!${q('#entry')}.hidden && ${q('#entry-mode')}.onclick != null`);
    await b.evaluate(`${q('#entry-mode')}.click()`);
    check(await b.evaluate(`${q('#entry-title')}.textContent === 'Join with an invite' && ${q('#submit-login')}.textContent === 'Continue' && !${q('#guest-fields')}.hidden`), 'paste form');
    await b.evaluate(`${q('#invite-link')}.value = 'https://elsewhere.invalid/client/#${h.pin}.${valid}'; ${q('#login')}.requestSubmit(); void 0`);
    check(await b.evaluate(`${q('#login-status')}.textContent`) === 'Open the invite on its host or paste a native Noise invite here.', 'a link for another host stays on the form');
    await b.evaluate(`${q('#invite-link')}.value = ${JSON.stringify(link(valid))}; ${q('#login')}.requestSubmit(); void 0`);
    await waitFor(b, 'pasted invite', `!${q('#invite')}.hidden && ${q('#inv-card')}.dataset.state === 'valid'`);
    check(await b.evaluate(`${q('#inv-title')}.textContent === 'After Hours' && ${q('#invite-link')}.value === ''`), 'a pasted link opens the invite page and leaves the field');
    check(b.pageErrors.length === 0, 'paths: no page errors', b.pageErrors);
  }

  // ---- used up between the preview and the join
  {
    const b = await open('race', 'desktop');
    const late = (await h.invite('mara', { maxUses: 1 })).invite;
    await visit(b, link(late));
    await hostApi(null, 'account', { op: 'join', invite: late, join_secret: randomBytes(32).toString('base64url'), display_name: 'Quick' });
    await b.evaluate(`${q('#inv-name')}.value = 'Slow'; ${q('#inv-name')}.dispatchEvent(new Event('input')); ${q('#inv-form')}.requestSubmit(); void 0`);
    await waitFor(b, 'used-up state after the join', `${q('#inv-card')}.dataset.state === 'exhausted'`);
    check(await b.evaluate(`${q('#inv-state-title')}.textContent === 'Invite used up' && ${q('#inv-form')}.hidden && ${q('#panes')}.hidden`), 'a refused join shows why, from a fresh preview');
    check(await b.evaluate(`${q('#inv-state-body')}.textContent.includes('Mara')`), 'the inviter previously shown stays available for recovery');
    await b.evaluate(`${q('#inv-replace')}.click(); ${q('#invite-link')}.value = ${JSON.stringify(link(valid))}; ${q('#login')}.requestSubmit()`);
    await waitFor(b, 'fresh invite', `${q('#inv-card')}.dataset.state === 'valid'`);
    check(await b.evaluate(`${q('#inv-name')}.value === 'Slow'`), 'a fresh invite on the same server preserves the entered name');
  }

  // A refused join rechecks the preview while the keyboard is on Join.
  {
    const b = await open('recheck', 'desktop');
    const one = await h.invite('mara', { maxUses: 1 });
    await visit(b, link(one.invite));
    await hostApi('mara', 'account', { op: 'revoke_invite', invite_id: one.invite_id });
    h.fixtures.previewDown = true;
    try {
      // Hold the recheck at loading so focus can be inspected before the refusal arrives.
      await b.evaluate(`const original = window.fetch;
        window.fetch = async (url, init) => {
          if (JSON.parse(init?.body || '{}')?.request?.command?.op === 'preview_invite') {
            window.fetch = original;
            await new Promise(resolve => { window.releasePreview = resolve; });
          }
          return original(url, init);
        }; void 0`);
      await b.send('Input.insertText', { text: 'Slow' });
      await b.evaluate(`${q('#inv-go')}.focus()`);
      await key(b, 'Enter');
      await waitFor(b, 'loading recheck', "typeof window.releasePreview === 'function'");
      check(await b.evaluate(`${q('#inv-card')}.dataset.state === 'loading' && document.activeElement === ${q('#inv-title')}`), 'focus stays in the card while the recheck is pending');
      if (shotDir) {
        for (const vp of Object.keys(VIEWPORTS)) {
          await viewport(b, vp);
          await capture(b, 'loading', vp);
        }
        await viewport(b, 'desktop');
      }
      await b.evaluate('window.releasePreview(); void 0');
      await waitFor(b, 'failed recheck', `${q('#inv-card')}.dataset.state === 'unreachable'`);
      const f = await b.evaluate(focusInfo);
      check(f.id === 'inv-retry' && f.ring, 'failed Join recheck focuses Try again with a visible ring', f);
    } finally { h.fixtures.previewDown = false; }
  }

  // ---- a join whose answer was lost took the last use: the stored secret finishes it
  for (const state of ['exhausted', 'expired', 'revoked']) {
    const b = await open('resume-' + state, 'desktop');
    const invite = await h.invite('mara', { maxUses: state === 'exhausted' ? 1 : 3, expiresIn: state === 'expired' ? 8 : undefined });
    const once = invite.invite;
    const name = 'Remy ' + state;
    await visit(b, link(once));
    await b.evaluate(`const original = window.fetch;
      window.fetch = async (url, init) => { const r = await original(url, init);
        if (JSON.parse(init?.body || '{}')?.request?.command?.op === 'join') { window.fetch = original; throw Error('Synthetic loss of join reply'); }
        return r; }; void 0`);
    await b.evaluate(`${q('#inv-name')}.value = ${JSON.stringify(name)}; ${q('#inv-name')}.dispatchEvent(new Event('input')); ${q('#inv-form')}.requestSubmit(); void 0`);
    await waitFor(b, 'the lost answer reported', `${q('#inv-status')}.textContent.includes('Synthetic loss')`);
    if (state === 'revoked') await hostApi('mara', 'account', { op: 'revoke_invite', invite_id: invite.invite_id });
    if (state === 'expired') await wait(Math.max(0, invite.expires_at * 1000 - Date.now() + 100));
    await until(state + ' preview from host', async () => {
      const preview = await hostApi(null, 'account', { op: 'preview_invite', invite: once });
      return preview.status === state;
    });
    await visit(b, link(once));
    check(await b.evaluate(`${q('#inv-title')}.textContent === location.host && ${q('#inv-stats')}.hidden && ${q('#inv-by-avatar')}.hidden && !${q('#inv-host')}.textContent.includes('Noise ')`), state + ': recovery names only the address');
    check(await b.evaluate(`${q('#inv-card')}.dataset.state === 'valid' && ${q('#inv-go')}.textContent === 'Finish joining' && ${q('#inv-terms')}.textContent === 'finishing your earlier join'`), state + ': this browser can finish its earlier join', await b.evaluate(`${q('#inv-terms')}.textContent`));
    if (shotDir && state === 'exhausted') {
      for (const vp of Object.keys(VIEWPORTS)) {
        await viewport(b, vp);
        await capture(b, 'resume', vp);
      }
    }
    await b.evaluate(`${q('#inv-name')}.value = 'Remy'; ${q('#inv-name')}.dispatchEvent(new Event('input')); ${q('#inv-form')}.requestSubmit(); void 0`);
    await waitFor(b, 'joined on the retry', `!${q('#panes')}.hidden && !${q('#message')}.disabled`, 30000);
    const remy = (await hostApi('jamie', 'account', { op: 'list_members' })).members.filter((m) => m.display_name === name);
    check(remy.length === 1 && await b.evaluate(`${q('#user-name')}.textContent === ${JSON.stringify(name)}`), state + ': the retry opens the original membership', remy.length);
    await b.close();
    browsers.splice(browsers.indexOf(b), 1);
  }

  // A membership created by a late reply stays recoverable after password sign-in.
  {
    const b = await open('held-reply', 'desktop');
    const invite = await h.invite('mara', { maxUses: 1 });
    const name = '😀'.repeat(32);
    await visit(b, link(invite.invite));
    await b.send('Input.insertText', { text: name + '😀' });
    check(await b.evaluate(`${q('#inv-status')}.textContent.includes('Use up to 32') && ${q('#inv-go')}.getAttribute('aria-disabled') === 'true'`), '33 code points show the inline length error');
    await b.evaluate(`${q('#inv-name')}.select()`);
    await b.send('Input.insertText', { text: name });
    check(await b.evaluate(`${q('#inv-name')}.value === ${JSON.stringify(name)} && ${q('#inv-go')}.getAttribute('aria-disabled') === 'false'`), 'the name input accepts 32 emoji');
    await b.evaluate(`const original = window.fetch;
      window.fetch = async (url, init) => {
        const response = await original(url, init);
        if (JSON.parse(init?.body || '{}')?.request?.command?.op === 'join') {
          window.fetch = original;
          await new Promise(resolve => { window.releaseJoin = resolve; });
        }
        return response;
      };
      ${q('#inv-form')}.requestSubmit(); void 0`);
    await waitFor(b, 'held guest join reply', "typeof window.releaseJoin === 'function'");
    check((await hostApi('jamie', 'account', { op: 'list_members' })).members.some(m => m.display_name === name), 'host stored all 32 emoji');
    await b.evaluate(`${q('#inv-signin')}.click();
      ${q('#username')}.value = 'jamie'; ${q('#password')}.value = ${JSON.stringify(h.password)};
      ${q('#login')}.requestSubmit(); void 0`);
    await waitFor(b, 'password sign-in completed', `!${q('#panes')}.hidden && ${q('#user-name')}.textContent === 'Jamie' && !${q('#message')}.disabled`);
    await b.evaluate(`window.passwordSession = sessionStorage.getItem('noise.web.session.v1');
      window.releaseJoin(); navigator.locks.request('noise-guest-join', () => true)`);
    const retained = await b.evaluate(`(async () => {
      const { hasPendingJoin } = await import('/client/invites.mjs');
      return passwordSession === sessionStorage.getItem('noise.web.session.v1') && ${q('#user-name')}.textContent === 'Jamie'
        && !localStorage.getItem('noise.web.guest.v1') && await hasPendingJoin(${JSON.stringify({ pin: h.pin, invite: invite.invite })});
    })()`);
    check(retained, 'late guest answer keeps the password session and its guest secret remains pending');
    await b.evaluate(`${q('#logout')}.click(); void 0`);
    await waitFor(b, 'password session signed out', `!${q('#entry')}.hidden && ${q('#panes')}.hidden`);
    await visit(b, link(invite.invite));
    await b.send('Input.insertText', { text: name });
    await key(b, 'Enter');
    await waitFor(b, 'recovered held membership', `!${q('#panes')}.hidden && ${q('#user-name')}.textContent === ${JSON.stringify(name)}`);
    await b.close();
    browsers.splice(browsers.indexOf(b), 1);
  }

  // A room invite's join answered after a password sign-in took over
  // (WP6+WP11 merge final-review fix 6): the late answer opens no room for
  // the signed-in account, even after an ordinary workspace refresh, and
  // the guest's join stays recoverable.
  {
    const b = await open('held-room-reply', 'desktop');
    const invite = await h.invite('mara', { maxUses: 1 });
    const room = h.channels.lounge;
    // Pasted on the sign-in page (Join with an invite), then joined.
    await b.navigate('about:blank');
    await b.navigate(h.origin + '/client/');
    await waitFor(b, 'sign-in page', `!${q('#entry')}.hidden && !!${q('#entry-mode')}`);
    await b.evaluate(`${q('#entry-mode')}.click(); ${q('#invite-link')}.value = ${JSON.stringify(link(invite.invite) + '~' + room)}; ${q('#login')}.requestSubmit(); void 0`);
    await waitFor(b, 'room invite page', `!${q('#invite')}.hidden && ${q('#inv-card')}.dataset.state === 'valid' && document.activeElement === ${q('#inv-name')}`);
    await b.send('Input.insertText', { text: 'Room Guest' });
    await b.evaluate(`const original = window.fetch;
      window.fetch = async (url, init) => {
        const response = await original(url, init);
        if (JSON.parse(init?.body || '{}')?.request?.command?.op === 'join') {
          window.fetch = original;
          await new Promise(resolve => { window.releaseJoin = resolve; });
        }
        return response;
      };
      ${q('#inv-form')}.requestSubmit(); void 0`);
    await waitFor(b, 'held room join reply', "typeof window.releaseJoin === 'function'");
    await b.evaluate(`${q('#inv-signin')}.click();
      ${q('#username')}.value = 'jamie'; ${q('#password')}.value = ${JSON.stringify(h.password)};
      ${q('#login')}.requestSubmit(); void 0`);
    await waitFor(b, 'password sign-in (room invite)', `!${q('#panes')}.hidden && ${q('#user-name')}.textContent === 'Jamie' && !${q('#message')}.disabled`);
    await waitFor(b, 'the room listed for Jamie', `!!${q(`#channels [data-id="${room}"]`)}`);
    const before = await b.evaluate(`${q('#channel-name')}.textContent`);
    await b.evaluate(`window.releaseJoin(); navigator.locks.request('noise-guest-join', () => true)`);
    // An ordinary refresh of the signed-in workspace (a channel added elsewhere).
    const extra = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'after-held-room', kind: 'text', private: false })).channel_id;
    // The refresh that lists it is the one that would take a pending room.
    await waitFor(b, 'workspace refreshed', `!!${q(`#channels [data-id="${extra}"]`)}`);
    const after = await b.evaluate(`(async () => {
      const { hasPendingJoin } = await import('/client/invites.mjs');
      return { channel: ${q('#channel-name')}.textContent, user: ${q('#user-name')}.textContent, prompt: !!document.querySelector('#voice-join-dialog[open], .join-prompt:not([hidden])'),
        pending: await hasPendingJoin(${JSON.stringify({ pin: h.pin, invite: invite.invite })}) };
    })()`);
    check(after.channel === before && after.user === 'Jamie' && !after.prompt && after.pending,
      'a late room-invite answer opens no room for the password account after a refresh; the guest join stays recoverable', { before, after });
    await b.close();
    browsers.splice(browsers.indexOf(b), 1);
  }

  // ---- unreachable, then Try again by keyboard
  {
    const b = await open('retry', 'desktop');
    h.fixtures.previewDown = true;
    await visit(b, link(valid));
    h.fixtures.previewDown = false;
    check(await b.evaluate(`${q('#inv-card')}.dataset.state === 'unreachable' && document.activeElement === ${q('#inv-retry')}`), 'unreachable focuses Try again');
    let f = await b.evaluate(focusInfo);
    check(f.ring, 'Try again shows a 2 px focus ring', f);
    await key(b, 'Enter');
    await waitFor(b, 'valid after Try again', `${q('#inv-card')}.dataset.state === 'valid'`);
    check(await b.evaluate(`document.activeElement === ${q('#inv-name')}`), 'after Try again the name field has focus');
  }

  // ---- keyboard join, focus rings and first arrival
  {
    let devJoin;
    const join = (await h.invite('mara', { maxUses: 5 })).invite;
    const b = await open('join', 'desktop');
    await visit(b, link(join));
    let f = await b.evaluate(focusInfo);
    check(f.id === 'inv-name', 'the name field has focus when the card is ready', f);
    check(f.ring, 'the name field shows a 2 px focus ring', f);
    // An empty name does not join.
    await key(b, 'Enter');
    await wait(200);
    check(await b.evaluate('window.joinRequests') === 0 && await b.evaluate(`document.activeElement === ${q('#inv-name')} && ${q('#inv-live')}.textContent === 'Enter a name to join.'`), 'Enter with no name stays on the field and says why');
    await b.send('Input.insertText', { text: 'Nova' });
    check(await b.evaluate(`${q('#inv-go')}.getAttribute('aria-disabled') === 'false' && !${q('#inv-hint')}.checkVisibility()`), 'a name enables Join');
    const order = [];
    for (let i = 0; i < 7; i++) {
      await key(b, 'Tab');
      f = await b.evaluate(focusInfo);
      order.push(f.id || 'portrait' + f.portrait);
      check(f.ring, 'focus ring on ' + order.at(-1), f);
      if (f.portrait === '2') await key(b, 'Space');
    }
    check(JSON.stringify(order) === JSON.stringify(['portrait0', 'portrait1', 'portrait2', 'portrait3', 'inv-upload', 'inv-go', 'inv-signin']), 'tab order through the card', order);
    check(await b.evaluate(`${q('[data-portrait="2"]')}.getAttribute('aria-pressed') === 'true' && document.querySelectorAll('#inv-pick [aria-pressed=true]').length === 1`), 'Space chooses a portrait');
    await key(b, 'Tab', { shift: true });
    f = await b.evaluate(focusInfo);
    check(f.id === 'inv-go' && f.offset === '2px', 'the accent Join button keeps its ring outside the fill', f);
    await key(b, 'Enter');
    await waitFor(b, 'signed in after joining', `!${q('#panes')}.hidden && ${q('#invite')}.hidden && !${q('#message')}.disabled`, 30000);
    await waitFor(b, 'first channel', `${q('#channels [aria-current=page]')}?.dataset.id === '${h.channels.general}'`);
    await waitFor(b, 'the joined row', `[...document.querySelectorAll('#feed .ev[data-kind=join]')].some((r) => r.textContent.includes('Nova joined'))`);
    await waitFor(b, 'the first-arrival composer', `${q('#message')}.placeholder === 'Say hi to #general'`);
    const arrival = await b.evaluate(`({ channel: ${q('#channel-name')}.textContent, placeholder: ${q('#message')}.placeholder, draft: ${q('#message')}.value,
      call: ${q('#sl-call-text')}.textContent, mic: window.micRequests, rooms: [...document.querySelectorAll('#channels .live-room')].filter((r) => r.checkVisibility()).length,
      row: [...document.querySelectorAll('#feed .ev[data-kind=join] .ev-text')].at(-1).textContent, dot: [...document.querySelectorAll('#feed .ev[data-kind=join] .dotlive')].at(-1).className,
      hint: ${q('#desktop-hint')}.checkVisibility(), hintText: ${q('#desktop-hint')}.textContent.replace(/\\s+/g, ' ').trim(),
      focus: document.activeElement === ${q('#message')} })`);
    check(arrival.channel === 'general' && arrival.placeholder === 'Say hi to #general' && arrival.draft === '', 'first arrival: #general, "Say hi", empty composer', arrival);
    check(arrival.call.startsWith('Not in a call') && arrival.mic === 0, 'first arrival: no call joined and no microphone', arrival);
    check(arrival.rooms >= 1, 'first arrival: the voice rooms are visible', arrival);
    check(arrival.row === 'Nova joined After Hours · invited by Mara' && arrival.dot === 'dotlive g', 'first arrival: the joined row', arrival);
    check(await b.evaluate("[...document.querySelectorAll('#feed .ev[data-kind=join]')].filter((r) => r.textContent.includes('Nova joined')).length") === 1, 'first join produces exactly one join row');
    check(arrival.hint && arrival.hintText.startsWith('Streaming games? The Windows app captures straight from the GPU.'), 'first arrival: the Windows app is suggested after joining', arrival);
    check(arrival.focus, 'first arrival: focus in the composer', arrival);
    await until('the chosen portrait saved', async () => {
      const m = (await hostApi('jamie', 'account', { op: 'list_members' })).members.find((x) => x.display_name === 'Nova');
      return !!m?.avatar_hash;
    });
    check(true, 'the chosen portrait is the new member’s avatar');
    // The join carried a device id: random, 43 characters, and the one stored for this profile.
    devJoin = await b.evaluate(`({ stored: localStorage.getItem('noise-device-id-v1'), sent: window.joinBodies.map((c) => c.device_id) })`);
    check(/^[A-Za-z0-9_-]{43}$/.test(devJoin.stored) && devJoin.sent.length === 1 && devJoin.sent[0] === devJoin.stored, 'the join sent the browser’s stored 43-character device id', devJoin);

    for (const vp of Object.keys(VIEWPORTS)) {
      await viewport(b, vp);
      const box = await b.evaluate(`(${rowBox})([...document.querySelectorAll('#feed .ev[data-kind=join]')].at(-1))`);
      check(JSON.stringify(box) === JSON.stringify(referenceRows[vp]), vp + ': first-arrival row matches the mockup', { box, reference: referenceRows[vp] });
      if (vp !== 'phone') await capture(b, 'first-arrival', vp);
    }
    await viewport(b, 'desktop');

    // The suggestion is dismissed by keyboard and not shown again.
    await b.evaluate(`${q('#desktop-hint-close')}.focus()`);
    f = await b.evaluate(focusInfo);
    check(f.ring, 'the dismiss button shows a focus ring', f);
    await key(b, 'Enter');
    check(await b.evaluate(`${q('#desktop-hint')}.hidden && document.activeElement === ${q('#message')}`), 'dismissed; focus back in the composer');
    await b.navigate(h.origin + '/client/');
    await waitFor(b, 'signed in again', `!${q('#panes')}.hidden && !${q('#message')}.disabled`, 30000);
    await wait(500);
    check(await b.evaluate(`${q('#desktop-hint')}.hidden && ${q('#message')}.placeholder === 'Message #general'`), 'suggested once; "Say hi" belongs to the first arrival only');
    // From a read channel, a single peer arrival while scrolled up stays quiet.
    await viewport(b, 'compact');
    await b.evaluate(`${q('#unread-read')}.click(); ${q('#feed')}.scrollTop = 0;`);
    await waitFor(b, 'reader scrolled away from the latest message', `${q('#feed')}.scrollHeight - ${q('#feed')}.clientHeight - ${q('#feed')}.scrollTop > 48 && !${q('#feed .newline')}`);
    const sidebar = '#channels button[data-id="' + h.channels.general + '"]';
    const chrome = `JSON.stringify([document.title, ${q(sidebar)}.classList.contains('has-unread'), ${q(sidebar)}.querySelector('.channel-badge')?.textContent])`;
    const before = await b.evaluate(chrome);
    await b.evaluate("window.joinNotifies = 0; addEventListener('noise:notify', () => joinNotifies++); void 0");
    await hostApi(null, 'account', { op: 'join', invite: join, join_secret: randomBytes(32).toString('base64url'), display_name: 'Quiet arrival' });
    await waitFor(b, 'another member’s join row', `[...document.querySelectorAll('#feed .ev[data-kind=join]')].some(row => row.textContent.includes('Quiet arrival joined'))`);
    check(await b.evaluate(`!${q('#feed .newline')} && ${q('#jump-present')}.hidden && ${q('#unread-bar')}.hidden`), 'a peer join leaves the NEW divider and both unread bars hidden');
    check(before === await b.evaluate(chrome) && await b.evaluate('joinNotifies === 0'), 'a peer join leaves the badge, title and notification counts alone');
    const pending = withLocalRead({ last_read_seq: 5, unread: 2, mentions: 1, last_other_seq: 7, last_mention_seq: 6, latest_seq: 8 }, 7);
    check(pending.unread === 0 && pending.mentions === 0, 'a newer join cannot bring back counts covered by a pending local read');
    await hostApi('jamie', 'account', { op: 'set_server_profile', name: 'New Hours' });
    await waitFor(b, 'existing join rows follow the renamed server', `[...document.querySelectorAll('#feed .ev[data-kind=join] .ev-text')].some(row => row.textContent.includes('Nova joined New Hours'))`);
    check(await b.evaluate(`![...document.querySelectorAll('#feed .ev[data-kind=join]')].some(row => row.textContent.includes('joined After Hours'))`), 'every visible join row uses the current server name');
    await hostApi('jamie', 'account', { op: 'set_server_profile', name: 'After Hours' });
    // The device id is still the one the join sent, after the reload above.
    check(await b.evaluate(`import('/client/invites.mjs').then((m) => m.deviceId() === localStorage.getItem('noise-device-id-v1') && m.deviceId() === ${JSON.stringify(devJoin.sent[0])})`), 'the device id survives a reload', devJoin);
    check(b.pageErrors.length === 0, 'join: no page errors', b.pageErrors);
  }

  // ---- a device ban holds against a fresh invite from the same browser profile, not another one
  {
    for (const x of browsers.splice(0)) await x.close().catch(() => {});
    const joinAs = async (b, invite, name) => {
      await visit(b, link(invite));
      await b.evaluate(`${q('#inv-name')}.value = ${JSON.stringify(name)}; ${q('#inv-name')}.dispatchEvent(new Event('input')); ${q('#inv-go')}.click(); void 0`);
      await waitFor(b, name + ' signed in', `!${q('#panes')}.hidden && ${q('#invite')}.hidden && !${q('#message')}.disabled`, 30000);
    };
    const a = await open('ban-a', 'desktop');
    await joinAs(a, (await h.invite('mara', { maxUses: 5 })).invite, 'Ban target');
    const devA = await a.evaluate(`({ stored: localStorage.getItem('noise-device-id-v1'), sent: window.joinBodies.map((c) => c.device_id) })`);
    check(/^[A-Za-z0-9_-]{43}$/.test(devA.stored) && devA.sent.length === 1 && devA.sent[0] === devA.stored, 'the guest’s join sent its device id', devA);
    const target = (await hostApi('jamie', 'account', { op: 'list_members' })).members.find((x) => x.display_name === 'Ban target');
    await hostApi('jamie', 'account', { op: 'ban_member', member_id: target.member_id, reason: 'device ban check' });
    const again = (await h.invite('mara', { maxUses: 5 })).invite;
    const refused = await a.evaluate(`import('/client/invites.mjs').then((m) => m.redeemInvite(${JSON.stringify(link(again))}, 'Back again')).then(() => 'joined', (e) => e.message)`);
    check(/banned/i.test(refused), 'the banned member’s browser is refused a fresh invite', refused);
    check(!(await a.evaluate(`import('/client/invites.mjs').then((m) => m.hasPendingJoin(${JSON.stringify({ pin: h.pin, invite: again })}))`)), 'the refused join leaves no join to finish on the device');
    check(!(await hostApi('jamie', 'account', { op: 'list_members' })).members.some((x) => x.display_name === 'Back again'), 'the refused join made no member');
    const other = await open('ban-b', 'desktop');
    await joinAs(other, again, 'Other device');
    const devB = await other.evaluate(`localStorage.getItem('noise-device-id-v1')`);
    check(devB !== devA.stored && /^[A-Za-z0-9_-]{43}$/.test(devB), 'another browser profile has its own device id', { devA: devA.stored, devB });
    check((await hostApi('jamie', 'account', { op: 'list_members' })).members.some((x) => x.display_name === 'Other device'), 'another device joins with the same invite');
  }

  // ---- first arrival on a phone: no Windows app suggestion, 44 px card.
  // The host is busy when the page opens after the join (every whoami
  // answers server_busy, fixture): the page waits, then says so, and Join
  // again opens the membership already made.
  {
    for (const x of browsers.splice(0)) await x.close().catch(() => {});
    const join = (await h.invite('mara', { maxUses: 5 })).invite;
    const b = await open('join-phone', 'phone');
    await visit(b, link(join));
    h.fixtures.busyWhoami = true;
    try {
      await b.evaluate(`${q('#inv-name')}.value = 'Pip'; ${q('#inv-name')}.dispatchEvent(new Event('input')); ${q('#inv-go')}.click(); void 0`);
      await waitFor(b, 'the busy message after joining', `${q('#inv-status')}.textContent !== ''`, 60000);
    } finally { h.fixtures.busyWhoami = false; }
    const busy = await b.evaluate(`({ status: ${q('#inv-status')}.textContent, go: ${q('#inv-go')}.textContent, off: ${q('#inv-go')}.getAttribute('aria-disabled'),
      name: ${q('#inv-name')}.value, readOnly: ${q('#inv-name')}.readOnly, invite: !${q('#invite')}.hidden })`);
    check(busy.status === 'You joined, but ' + new URL(h.origin).host + ' is busy. Press Join again in a moment.' && busy.go === 'Join as a guest'
      && busy.off === 'false' && busy.name === 'Pip' && !busy.readOnly && busy.invite, 'a busy host after joining: said so, Join usable again', busy);
    const members = async () => (await hostApi('jamie', 'account', { op: 'list_members' })).members.filter((m) => m.display_name === 'Pip').length;
    check(await members() === 1, 'the join itself went through once');
    await b.evaluate(`${q('#inv-go')}.click(); void 0`);
    await waitFor(b, 'phone signed in', `!${q('#panes')}.hidden && !${q('#message')}.disabled`, 30000)
      .catch(async (e) => { throw Error(e.message + ': ' + JSON.stringify(await b.evaluate(`({ status: ${q('#inv-status')}.textContent, state: ${q('#inv-card')}.dataset.state, go: ${q('#inv-go')}.textContent, panes: ${q('#panes')}.hidden, invite: ${q('#invite')}.hidden, login: ${q('#login-status')}.textContent, errors: 0 })`)) + ' ' + JSON.stringify(b.pageErrors)); });
    await wait(400);
    await waitFor(b, 'phone first-arrival composer', `${q('#message')}.placeholder === 'Say hi to #general'`);
    check(await b.evaluate(`${q('#desktop-hint')}.hidden && ${q('#sl-call-text')}.textContent.startsWith('Not in a call') && window.micRequests === 0`), 'phone: first arrival without the Windows suggestion');
    check(await members() === 1, 'Join again opened the same membership');
    await capture(b, 'first-arrival', 'phone');

  }

  console.log(`invites: ok (${checks} checks)`);
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.close();
}
