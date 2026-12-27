// App shell check (UX work package 2): server name and icon for everyone
// (pushed by the host's event, with a busy icon read retried), channel topic,
// named layouts and modal drawers, the sidebar, members, statusline and
// notices, the DM badge, Ctrl K (opens the palette), touch targets, the feed staying at the
// bottom and the Windows caption chrome. Runs against the dev-ui harness:
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/app-shell.mjs [--binary path]
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, retryingApi, wait } from './util.mjs';

const binaryArg = process.argv.indexOf('--binary');

const { until, waitFor } = poller(150);
const size = (b, width, height) => b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
const visible = (b, sel) => b.evaluate(`!!${q(sel)}?.checkVisibility()`);
const refresh = async (b) => { await b.evaluate("window.dispatchEvent(new Event('noise:refresh'))"); await wait(400); };

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary: binaryArg > 0 ? process.argv[binaryArg + 1] : undefined, log: () => {} });
const browsers = [];
// Direct host calls from the test retry a busy host (four database slots).
const hostApi = retryingApi(h);
// The current server's tile without its mention badge (work package 4).
const tileText = "[...document.querySelector('#server-list .server-mark[aria-current]').childNodes].filter((n) => !n.classList?.contains('badge')).map((n) => n.textContent).join('')";
try {
  const open = async (key) => {
    const b = await launchBrowser({ label: 'app-shell-' + key, disableGpu: true });
    browsers.push(b);
    await size(b, 1440, 900);
    await b.navigate(h.signInUrl(key));
    await waitFor(b, key + ' signed in', "!document.querySelector('#panes').hidden && document.querySelector('#feed').textContent.includes('joining after Mara')");
    return b;
  };
  const owner = await open('jamie');
  const member = await open('rik');

  // The header shows the seeded #general topic.
  for (const b of [owner, member])
    await waitFor(b, 'channel topic', q('#channel-topic') + ".textContent === 'Game nights, builds and everything in between'");

  // Server name and icon: set on the host, shown to every member.
  for (const b of [owner, member]) {
    await waitFor(b, 'server name from the host', q('#server-heading') + ".textContent === 'After Hours'");
    assert.equal(await b.evaluate(tileText), 'AH');
    assert.equal(await b.evaluate("localStorage.getItem('noise.serverAlias.v1')"), null);
  }
  assert.equal(await member.evaluate(q('[data-page=health]') + '.hidden'), true, 'members do not see Overview');
  await click(member, '#server-actions');
  assert.equal(await visible(member, '#server-profile-settings'), false, 'members get no server settings item');
  await member.evaluate(q('#server-menu') + '.hidePopover()');

  await click(owner, '#server-actions');
  await waitFor(owner, 'owner server menu', q('#server-menu') + ".matches(':popover-open') && " + q('#server-profile-settings') + '.checkVisibility()');
  await click(owner, '#server-profile-settings');
  await waitFor(owner, 'overview page', q('#server-identity') + '.checkVisibility()');
  assert.equal(await owner.evaluate(q('#server-name-input') + '.value'), 'After Hours');
  const setName = (value) => owner.evaluate(`${q('#server-name-input')}.value = ${JSON.stringify(value)};
    ${q('#server-name-input')}.dispatchEvent(new Event('input', { bubbles: true })); void 0`);
  // A refused save keeps what was typed.
  await setName('Late\tNights');
  await owner.evaluate(q('#server-profile-form') + '.requestSubmit()');
  await waitFor(owner, 'refused save reported', q('#server-profile-status') + ".textContent.startsWith('Not saved')");
  assert.equal(await owner.evaluate(q('#server-name-input') + '.value'), 'Late\tNights');
  await setName('Late Nights');
  // The member's first icon reads come back server_busy, beyond the retries:
  // the icon must still arrive on a later report rather than never.
  await member.evaluate(`(() => {
    window.iconBusy = 6;
    const real = window.fetch;
    window.fetch = async (url, init) => {
      if (window.iconBusy > 0 && typeof init?.body === 'string' && init.body.includes('"get_server_icon"')) {
        window.iconBusy--;
        return new Response(JSON.stringify({ ok: false, error: 'server_busy' }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      return real(url, init);
    };
  })()`);
  await owner.evaluate(`(async () => {
    const canvas = document.createElement('canvas'); canvas.width = canvas.height = 64;
    const c = canvas.getContext('2d'); c.fillStyle = '#2244cc'; c.fillRect(0, 0, 64, 64);
    const png = await new Promise((r) => canvas.toBlob(r, 'image/png'));
    const t = new DataTransfer(); t.items.add(new File([png], 'icon.png', { type: 'image/png' }));
    const input = ${q('#server-icon-file')}; input.files = t.files; input.dispatchEvent(new Event('change', { bubbles: true }));
  })()`);
  await waitFor(owner, 'icon preview', q('#server-icon-preview img') + "?.src.startsWith('blob:')");
  await owner.evaluate(q('#server-profile-form') + '.requestSubmit()');
  await waitFor(owner, 'saved', q('#server-profile-status') + ".textContent.startsWith('Saved')");
  await click(owner, '#settings-close');
  // No Refresh: the host's channels event alone brings the name at once...
  await waitFor(member, 'member sees the new name from the event', q('#server-heading') + ".textContent === 'Late Nights' && document.title === 'Late Nights · Noise'", 25000);
  // ...and the icon on a later report, after a first load ran out of busy
  // retries (before the fix, one failure stopped icon loads for good).
  await waitFor(member, 'icon after a later report', 'window.iconBusy === 0 && ' + q('#server-list .server-mark[aria-current] img') + "?.src.startsWith('blob:')", 40000);
  // A device alias still overrides, for this device only.
  await member.evaluate(`${q('#connection-alias')}.value = 'My LAN'; ${q('#connection-alias')}.dispatchEvent(new Event('input')); void 0`);
  assert.equal(await member.evaluate(q('#server-heading') + '.textContent'), 'My LAN');
  await member.evaluate(`${q('#connection-alias')}.value = ''; ${q('#connection-alias')}.dispatchEvent(new Event('input')); void 0`);
  assert.equal(await member.evaluate(q('#server-heading') + '.textContent'), 'Late Nights');
  // Put the demo back: name restored, icon removed. A new icon still
  // encoding when Remove is pressed must not overwrite the removal.
  await click(owner, '#server-actions');
  await click(owner, '#server-profile-settings');
  await setName('After Hours');
  await owner.evaluate(`(async () => {
    const real = window.createImageBitmap;
    window.iconEncodes = 0;
    window.createImageBitmap = async (...args) => {
      await new Promise((resolve) => { window.releaseIcon = resolve; });
      window.createImageBitmap = real;
      try { return await real(...args); } finally { setTimeout(() => window.iconEncodes++, 300); }
    };
    const canvas = document.createElement('canvas'); canvas.width = canvas.height = 64;
    const c = canvas.getContext('2d'); c.fillStyle = '#cc4422'; c.fillRect(0, 0, 64, 64);
    const png = await new Promise((r) => canvas.toBlob(r, 'image/png'));
    const t = new DataTransfer(); t.items.add(new File([png], 'late.png', { type: 'image/png' }));
    const input = ${q('#server-icon-file')}; input.files = t.files; input.dispatchEvent(new Event('change', { bubbles: true }));
  })()`);
  await waitFor(owner, 'icon encode pending', "typeof window.releaseIcon === 'function'");
  await click(owner, '#server-icon-remove');
  await owner.evaluate('window.releaseIcon(); void 0');
  await waitFor(owner, 'late encode finished', 'window.iconEncodes === 1');
  assert.deepEqual(await owner.evaluate(`({
    state: ${q('#server-icon-state')}.textContent,
    img: !!${q('#server-icon-preview img')},
    removeDisabled: ${q('#server-icon-remove')}.disabled,
  })`), { state: 'Icon removed · save to apply', img: false, removeDisabled: true }, 'Remove stays staged after a late encode');
  await owner.evaluate(q('#server-profile-form') + '.requestSubmit()');
  await waitFor(owner, 'restored', q('#server-profile-status') + ".textContent.startsWith('Saved')");
  await click(owner, '#settings-close');
  await waitFor(owner, 'initials again', tileText + " === 'AH'");
  // A save clears only what it sent: a name typed while it is pending stays a
  // draft, through the save and the refresh after it.
  await owner.evaluate(`(() => {
    const real = window.fetch;
    window.holdProfile = true;
    window.fetch = async (url, init) => {
      if (window.holdProfile && typeof init?.body === 'string' && init.body.includes('"set_server_profile"')) {
        await new Promise((resolve) => { window.releaseProfile = resolve; });
      }
      return real(url, init);
    };
  })()`);
  await click(owner, '#server-actions');
  await click(owner, '#server-profile-settings');
  await setName('Night Shift');
  await owner.evaluate(q('#server-profile-form') + '.requestSubmit()');
  await waitFor(owner, 'profile save pending', "typeof window.releaseProfile === 'function'");
  await setName('Night Shift Crew');
  await owner.evaluate('window.holdProfile = false; window.releaseProfile(); void 0');
  await waitFor(owner, 'saved, newer draft kept', q('#server-profile-status') + ".textContent === 'Saved. Your newer changes are not saved yet.'");
  await waitFor(owner, 'refresh brings the saved name', q('#server-heading') + ".textContent === 'Night Shift'");
  assert.equal(await owner.evaluate(q('#server-name-input') + '.value'), 'Night Shift Crew', 'the newer draft survives the save and the refresh');
  await setName('After Hours');
  await owner.evaluate(q('#server-profile-form') + '.requestSubmit()');
  await waitFor(owner, 'name restored', q('#server-profile-status') + ".textContent.startsWith('Saved. Everyone')");
  await click(owner, '#settings-close');
  await waitFor(owner, 'heading restored', q('#server-heading') + ".textContent === 'After Hours'");

  // Members: grouped by activity, crown for the owner, long offline lists fold.
  const groups = await owner.evaluate("[...document.querySelectorAll('#online-members .member-group h3')].map(h => h.textContent)");
  assert.ok(groups.includes('Online') && groups.includes('Offline'), 'groups: ' + groups.join(', '));
  assert.ok(await owner.evaluate("[...document.querySelectorAll('#online-members .member')].some(m => m.lastChild.textContent === 'Jamie' && m.querySelector('.member-crown'))"));
  const offline = () => owner.evaluate("document.querySelectorAll('#online-members .member.is-offline').length");
  if (await owner.evaluate("!!document.querySelector('.member-more')")) {
    const before = await offline();
    await click(owner, '.member-more');
    assert.ok((await offline()) > before, 'Show more reveals the rest');
  }

  // Sidebar: sections collapse (kept per device), the open channel stays.
  await click(owner, '#channels .sec-toggle');
  assert.equal(await owner.evaluate(q('#channels .sec-toggle') + ".getAttribute('aria-expanded')"), 'false');
  assert.equal(await owner.evaluate("[...document.querySelectorAll('#channels .channel-section:first-child > button[data-id]')].filter(b => b.checkVisibility()).length"), 1);
  await owner.navigate(h.origin + '/client/');
  await waitFor(owner, 'reloaded', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels .sec-toggle')");
  assert.equal(await owner.evaluate(q('#channels .sec-toggle') + ".getAttribute('aria-expanded')"), 'false');
  await click(owner, '#channels .sec-toggle');

  // Both parts are opt-in. Exercise their old geometry after opting in.
  await owner.evaluate("for (const id of ['statusline-on','shortcut-hints']) { const el=document.getElementById(id); if(!el.checked)el.click(); }");
  // Statusline: minimal when not in a call, hints beside the call segment,
  // no sync segment (Refresh and the sync time live in the server menu).
  await waitFor(owner, 'statusline idle text', q('#sl-call-text') + ".textContent === 'Not in a call · After Hours'");
  assert.equal(await owner.evaluate("!document.querySelector('#refresh')"), true, 'no statusline refresh segment');
  // The sync time is only stamped after a successful refresh; a busy host may
  // delay the first one, so wait instead of sampling once.
  await waitFor(owner, 'menu sync time', '!!' + q('#menu-refresh') + '.dataset.synced');
  assert.equal(await owner.evaluate(`Math.round(${q('#sl-palette')}.getBoundingClientRect().left - ${q('#sl-call')}.getBoundingClientRect().right)`), 20, 'Ctrl K hint sits after the call segment and the mockup’s 20 px spacer (.seg.sp)');
  assert.equal(await owner.evaluate("[...document.querySelectorAll('.statusline .sl-detail')].every(el => el.tagName === 'SPAN')"), true, 'detail segments are text');
  // A full sync keeps upkeep in Account. Refresh there keeps the roster.
  await click(owner, '#server-actions');
  assert.equal(await owner.evaluate(q('#menu-refresh') + '.checkVisibility()'), false);
  await click(owner, '#server-actions');
  await click(owner, '#open-settings');
  await click(owner, '[data-page=profile]');
  await click(owner, '#account-refresh');
  await click(owner, '#settings-close');
  await wait(800);
  assert.equal(await owner.evaluate(q('#online-members') + ".textContent.includes('unavailable')"), false);
  assert.ok(await owner.evaluate("document.querySelectorAll('#online-members .member').length") > 3);
  // A refresh whose roster stays busy through the retries is partial: the
  // roster keeps its last state, the sync time does not move and the menu
  // says so; a settings save reports it too.
  await owner.evaluate(`(() => {
    const real = window.fetch;
    window.rosterBusy = false;
    window.fetch = async (url, init) => {
      if (window.rosterBusy && typeof init?.body === 'string' && init.body.includes('"online_members"')) {
        return new Response(JSON.stringify({ ok: false, error: 'server_busy' }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      return real(url, init);
    };
  })()`);
  const fullSync = await owner.evaluate(q('#menu-refresh') + '.dataset.synced');
  const rosterSize = await owner.evaluate("document.querySelectorAll('#online-members .member').length");
  await owner.evaluate("window.rosterBusy = true; window.dispatchEvent(new Event('noise:refresh')); void 0");
  await waitFor(owner, 'partial refresh marked', q('#menu-refresh') + ".dataset.partial === 'true' && " + q('#menu-synced') + ".textContent === 'partial'", 30000);
  assert.equal(await owner.evaluate(q('#menu-refresh') + '.dataset.synced'), fullSync, 'a partial refresh keeps the last full sync time');
  assert.ok((await owner.evaluate(q('#menu-refresh') + '.title')).includes('partial'), 'the menu item explains it');
  assert.equal(await owner.evaluate("document.querySelectorAll('#online-members .member').length"), rosterSize, 'the roster keeps its last state');
  await owner.evaluate("window.rosterBusy = false");
  await click(owner, '#server-actions');
  await click(owner, '#menu-refresh');
  await waitFor(owner, 'full refresh again', '!' + q('#menu-refresh') + '.dataset.partial && ' + q('#menu-synced') + ".textContent !== 'partial'", 30000);
  // Notices have their own live region: shown with the statusline off too.
  await owner.evaluate(`${q('#statusline-on')}.click(); void 0`);
  await waitFor(owner, 'statusline off', "document.body.dataset.statusline === 'off' && !" + q('#statusline') + '.checkVisibility()');
  // Threads, pins (WP6) and search (WP5) all answer now: the search hook's
  // event goes unanswered once (not dispatched), so the page says so in a notice.
  await owner.evaluate("(() => { const send = window.dispatchEvent; window.dispatchEvent = () => { window.dispatchEvent = send; return true; }; })(); void 0");
  await owner.evaluate(`${q('#head-search')}.click(); void 0`);
  await waitFor(owner, 'notice shown', q('#notice') + ".checkVisibility({ visibilityProperty: true }) && " + q('#notice') + ".textContent.includes('Message search')");
  assert.equal(await owner.evaluate(q('#notice') + ".getAttribute('role')"), 'status');
  assert.equal(await owner.evaluate(q('#channel-topic') + '.textContent'), 'Game nights, builds and everything in between', 'notices leave the topic alone');
  await owner.evaluate(`${q('#statusline-on')}.click(); void 0`);
  await waitFor(owner, 'statusline on', q('#statusline') + '.checkVisibility()');

  // Channel topic: the owner edits it in Settings; members see it from the event.
  await click(owner, '#open-settings');
  await click(owner, '[data-page=server]');
  await owner.evaluate(`${q('#manage-channel')}.value = '${h.channels.general}'; ${q('#manage-channel')}.dispatchEvent(new Event('change')); void 0`);
  const setTopic = (value) => owner.evaluate(`${q('#manage-topic')}.value = ${JSON.stringify(value)}; ${q('#manage-topic')}.dispatchEvent(new Event('input')); ${q('#topic-form')}.requestSubmit(); void 0`);
  await setTopic('Tabs\tare not allowed');
  await waitFor(owner, 'refused topic', q('#settings-status') + ".textContent.includes('invalid')");
  assert.equal(await owner.evaluate(q('#manage-topic') + '.value'), 'Tabs\tare not allowed', 'a refused topic stays typed');
  // Saved while the roster stays busy: the save says its refresh was partial.
  await owner.evaluate('window.rosterBusy = true; void 0');
  await setTopic('Builds tonight');
  await waitFor(owner, 'topic saved', q('#settings-status') + ".textContent.startsWith('Topic saved.')", 30000);
  assert.ok((await owner.evaluate(q('#settings-status') + '.textContent')).includes('Part of the page couldn’t refresh'), 'a save says its refresh was partial');
  await owner.evaluate('window.rosterBusy = false; void 0');
  await click(owner, '#settings-close');
  await waitFor(member, 'member sees the topic from the event', q('#channel-topic') + ".textContent === 'Builds tonight'", 25000);
  await hostApi('jamie', 'account', { op: 'set_channel_topic', channel_id: h.channels.general, topic: 'Game nights, builds and everything in between' });

  // DM badge: a batch that also carries presence still counts the DM.
  await owner.evaluate(q('#channels') + `.querySelector('button[data-id="${h.channels.general}"]').click()`);
  const rik = h.members.rik.member_id;
  const dm = (await hostApi('rik', 'account', { op: 'open_dm', member_id: h.members.jamie.member_id })).channel_id;
  // The seeded DMs may already count: Rik's must add exactly one.
  const dmBadge = () => owner.evaluate(`(() => { const b = ${q('#rail-dm-badge')}; return b.hidden ? 0 : Number(b.textContent); })()`);
  const baseline = await dmBadge();
  await Promise.all([
    hostApi('rik', 'account', { op: 'online_members', client_id: 'app-shell-burst' }),
    hostApi('rik', 'history', { op: 'send_message', channel_id: dm, client_message_id: 'app-shell-dm-' + rik, body: 'ping from the badge test' }),
  ]);
  await waitFor(owner, 'Rik’s DM unread', `!!${q('#inbox-list')}.querySelector('button[data-id="${dm}"].has-unread')`, 25000);
  await waitFor(owner, 'DM badge', q('#rail-dm-badge') + '.checkVisibility() && ' + q('#rail-dm-badge') + `.textContent === '${baseline + 1}'`, 25000);

  // Me strip: mute and deafen work outside a call.
  await click(owner, '#me-mute');
  assert.equal(await owner.evaluate(q('#me-mute') + ".getAttribute('aria-pressed')"), 'true');
  assert.equal(await owner.evaluate(q('#user-status') + '.textContent'), 'Online · muted');
  await click(owner, '#me-mute');
  await click(owner, '#me-deafen');
  assert.equal(await owner.evaluate(q('#me-deafen') + ".getAttribute('aria-pressed')"), 'true');
  await click(owner, '#me-deafen');

  // Ctrl K: a cancelable noise:palette event; the command palette (UX work
  // package 9) handles it and opens. scripts/browser/palette.mjs covers it.
  await owner.evaluate("window.paletteSeen = 0; addEventListener('noise:palette', () => window.paletteSeen++); void 0");
  await owner.evaluate("document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', code: 'KeyK', ctrlKey: true, bubbles: true, cancelable: true }))");
  assert.equal(await owner.evaluate('window.paletteSeen'), 1);
  assert.equal(await owner.evaluate(q('#palette') + '.open'), true, 'Ctrl K opens the palette');
  assert.equal(await owner.evaluate('document.activeElement.id'), 'palette-input');
  await click(owner, '#palette .pal-close');
  assert.equal(await owner.evaluate(q('#palette') + '.open'), false);

  // Rail: the Noise mark swaps the channel list for the direct messages
  // inbox and keeps the chat on screen (inbox option A). A row opens the
  // DM; this server's tile goes back to its channels and its last channel.
  await click(owner, `#channels button[data-id="${h.channels.general}"]`);
  assert.equal(await owner.evaluate(q('#channels') + `.querySelector('button[data-id="${dm}"]')`), null, 'no DM section under the channels');
  await click(owner, '#rail-dms');
  await waitFor(owner, 'inbox open', `${q('#inbox')}.checkVisibility() && !${q('#channels')}.checkVisibility() && !${q('#jump')}.checkVisibility()`);
  assert.equal(await owner.evaluate(q('#rail-dms') + ".getAttribute('aria-current')"), 'page');
  assert.equal(await owner.evaluate(q('#channel-symbol') + ".getAttribute('href')"), '#i-hash', 'the chat stays on #general');
  assert.equal(await owner.evaluate(q('#me-strip') + '.checkVisibility() && ' + q('#voice-dock') + '.isConnected'), true, 'call and me controls stay');
  assert.equal(await owner.evaluate(q('#inbox-title') + '.textContent'), 'Direct messages');
  assert.ok(await owner.evaluate(q(`#inbox-list button[data-id="${dm}"] .inbox-context`) + '.textContent.length > 0'), 'a DM row names its server');
  // Find: filters by name; Escape clears it.
  await owner.evaluate(`(() => { const f = ${q('#inbox-find')}; f.value = 'zzzz'; f.dispatchEvent(new Event('input')); })()`);
  assert.equal(await owner.evaluate(q('#inbox-list') + '.querySelectorAll("button[data-id]").length'), 0);
  assert.ok(await owner.evaluate(q('#inbox-list .inbox-empty') + '.textContent.includes("zzzz")'));
  await owner.evaluate(`${q('#inbox-find')}.focus(); ${q('#inbox-find')}.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })); void 0`);
  assert.equal(await owner.evaluate(q('#inbox-find') + '.value'), '');
  assert.ok(await owner.evaluate(q(`#inbox-list button[data-id="${dm}"]`) + ' !== null'));
  await click(owner, `#inbox-list button[data-id="${dm}"]`);
  await waitFor(owner, 'DM open', q('#channel-symbol') + ".getAttribute('href') === '#i-at' && " + q(`#inbox-list button[data-id="${dm}"]`) + ".getAttribute('aria-current') === 'page'");
  assert.equal(await owner.evaluate(q('#inbox') + '.checkVisibility()'), true, 'the inbox stays open on a DM');
  assert.equal(await owner.evaluate("document.querySelectorAll('.server-rail [aria-current]').length"), 1);
  assert.equal(await owner.evaluate("getComputedStyle(document.querySelector('[data-local-server]'), '::before').height"), '0px');
  await click(owner, '#server-list [data-local-server]');
  await waitFor(owner, 'server is current again', q('#server-list [data-local-server][aria-current=page]'));
  await waitFor(owner, 'back to the channels', `${q('#inbox')}.hidden && ${q('#channels')}.checkVisibility() && ${q('#channel-symbol')}.getAttribute('href') === '#i-hash'`);
  assert.equal(await owner.evaluate(q('#server-menu') + ".matches(':popover-open')"), false, 'the tile went back instead of opening the menu');
  assert.equal(await owner.evaluate(q(`#channels button[data-id="${h.channels.general}"]`) + ".getAttribute('aria-current')"), 'page');
  // Opening a DM from elsewhere (the palette, a notification, Message)
  // shows it in the inbox.
  await owner.evaluate(`window.dispatchEvent(new CustomEvent('noise-desktop-notification', { detail: { channelId: ${dm} } })); void 0`);
  await waitFor(owner, 'notified DM in the inbox', `${q('#inbox')}.checkVisibility() && ${q('#channel-symbol')}.getAttribute('href') === '#i-at'`);
  await click(owner, '#rail-dms');
  await waitFor(owner, 'the mark closes the inbox', `${q('#inbox')}.hidden && ${q('#channels')}.checkVisibility()`);
  await click(owner, `#channels button[data-id="${h.channels.general}"]`);

  // Named layouts.
  const layoutAt = async (w, ht = 800) => { await size(owner, w, ht); await wait(150); return owner.evaluate('document.body.dataset.layout'); };
  assert.equal(await layoutAt(1440, 900), 'wide');
  assert.equal(await visible(owner, '#people'), true);
  assert.equal(await layoutAt(1240), 'regular');
  assert.equal(await visible(owner, '#people'), true);
  assert.equal(await layoutAt(1000), 'compact');
  assert.equal(await visible(owner, '#people'), false, 'members are a drawer at compact');
  assert.equal(await visible(owner, '#head-more'), true);
  assert.equal(await visible(owner, '#head-search'), true);
  assert.equal(await owner.evaluate(q('#navigation') + '.getBoundingClientRect().width'), 232);
  await owner.evaluate(q('#people-toggle') + '.focus()');
  await click(owner, '#people-toggle');
  await waitFor(owner, 'members drawer', q('#people') + '.checkVisibility()');
  // Modal drawer: focus inside, covered content inert, Escape returns focus.
  assert.equal(await owner.evaluate(q('#people') + '.contains(document.activeElement)'), true, 'focus moves into the drawer');
  assert.equal(await owner.evaluate(q('#channel-head') + '.inert && ' + q('#navigation') + '.inert'), true, 'covered content is inert');
  await owner.evaluate("document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))");
  await waitFor(owner, 'drawer closed', '!' + q('#people') + '.checkVisibility()');
  assert.equal(await owner.evaluate('document.activeElement?.id'), 'people-toggle', 'focus returns to the toggle');
  assert.equal(await owner.evaluate(q('#channel-head') + '.inert'), false);
  await click(owner, '#people-toggle');
  await waitFor(owner, 'members drawer again', q('#people') + '.checkVisibility()');
  await click(owner, '#people-scrim');
  await waitFor(owner, 'drawer closed by the scrim', '!' + q('#people') + '.checkVisibility()');
  await click(owner, '#head-more');
  await waitFor(owner, 'More menu', q('#head-menu') + ".matches(':popover-open') && document.querySelectorAll('#head-menu button').length === 3 && !document.querySelector('#head-menu [data-ctl=\"head-menu:head-search\"]')");
  await owner.evaluate(q('#head-menu') + '.hidePopover()');
  assert.equal(await layoutAt(760), 'narrow');
  assert.equal(await visible(owner, '#navigation'), false);
  assert.equal(await visible(owner, '.server-rail'), true, 'the rail stays at narrow');
  await click(owner, '#nav-toggle');
  await waitFor(owner, 'channel drawer', q('#navigation') + '.checkVisibility()');
  await click(owner, '#drawer-scrim');
  await waitFor(owner, 'channel drawer closed', '!' + q('#navigation') + '.checkVisibility()');
  assert.equal(await layoutAt(600), 'phone');
  // Phone: shell controls are at least the 44 px touch token.
  const small = await owner.evaluate(`[...document.querySelectorAll('.channel-head .icon-button, #channels .channel-section > button, .me-controls .icon-button')]
    .filter(el => el.checkVisibility()).map(el => el.getBoundingClientRect()).filter(r => r.width < 44 || r.height < 44).length`);
  assert.equal(small, 0, 'phone targets under 44 px');
  // The open phone drawer (rail and channels): every interactive element
  // is at least 44 × 44 (its own box or the --tap hit box around it).
  await size(owner, 390, 844);
  await wait(150);
  await click(owner, '#nav-toggle');
  await waitFor(owner, 'phone drawer', q('#navigation') + '.checkVisibility()');
  // Interactive elements under `roots` smaller than 44 × 44 (own box or the
  // --tap ::after hit box around it).
  const tinyTargets = (roots) => owner.evaluate(`[...document.querySelectorAll(${JSON.stringify(roots)})].flatMap(root =>
    [...root.querySelectorAll('button, a[href], input, select, textarea, summary, [role="button"], [role="menuitem"], [tabindex]:not([tabindex="-1"])')])
    .filter(el => el.checkVisibility() && !el.closest('[inert]'))
    .map(el => {
      const r = el.getBoundingClientRect();
      const hit = getComputedStyle(el, '::after');
      const pad = hit.content !== 'none' && hit.position === 'absolute' ? { w: parseFloat(hit.width) || 0, h: parseFloat(hit.height) || 0 } : { w: 0, h: 0 };
      return { el, w: Math.max(r.width, pad.w), h: Math.max(r.height, pad.h) };
    })
    .filter(({ w, h }) => w < 43.5 || h < 43.5)
    .map(({ el, w, h }) => (el.id || el.getAttribute('aria-label') || el.textContent.trim().slice(0, 24) || el.className || el.tagName) + ' ' + Math.round(w) + 'x' + Math.round(h))`);
  assert.deepEqual(await tinyTargets('.server-rail, #navigation'), [], 'phone drawer targets under 44 px');
  // The Server menu, opened from the drawer.
  await click(owner, '#server-actions');
  // (measured once the opening scale transition has settled)
  await waitFor(owner, 'phone server menu', q('#server-menu') + ".matches(':popover-open') && " + q('#server-menu button') + ".checkVisibility() && getComputedStyle(" + q('#server-menu') + ").transform === 'none'");
  assert.ok(await owner.evaluate("document.querySelectorAll('#server-menu button').length") >= 2, 'server menu rows');
  assert.deepEqual(await tinyTargets('#server-menu'), [], 'phone server menu targets under 44 px');
  await owner.evaluate(q('#server-menu') + '.hidePopover()');
  await click(owner, '#drawer-scrim');
  await waitFor(owner, 'phone drawer closed', '!' + q('#navigation') + '.checkVisibility()');
  // The People drawer, with its folded offline list ("Show N more"): on a
  // phone Members is under More (the header keeps Invite).
  assert.equal(await visible(owner, '#people-toggle'), false, 'no Members button in the phone header');
  await click(owner, '#head-more');
  await waitFor(owner, 'More menu with Members', q('#head-menu') + ".matches(':popover-open') && [...document.querySelectorAll('#head-menu button')].some((x) => x.textContent === 'Members')");
  await owner.evaluate("[...document.querySelectorAll('#head-menu button')].find((x) => x.textContent === 'Members').click()");
  await waitFor(owner, 'phone people drawer', q('#people') + '.checkVisibility()');
  assert.equal(await owner.evaluate(q('#people .member-more') + '?.checkVisibility() ?? false'), true, 'the offline list folds behind Show more');
  assert.deepEqual(await tinyTargets('#people'), [], 'phone people drawer targets under 44 px');
  await click(owner, '#people-scrim');
  await waitFor(owner, 'phone people drawer closed', '!' + q('#people') + '.checkVisibility()');

  // The feed stays at the bottom after images load at the 820 × 560 minimum.
  await size(owner, 820, 560);
  await owner.navigate(h.origin + '/client/');
  await waitFor(owner, 'feed rendered', "document.querySelector('#feed').textContent.includes('joining after Mara') && [...document.images].every(i => i.complete)");
  await wait(600);
  const gap = await owner.evaluate("(f => f.scrollHeight - f.scrollTop - f.clientHeight)(document.querySelector('#feed'))");
  assert.ok(gap < 2, 'feed is ' + gap + 'px from the bottom');

  // Noise for Windows: the caption buttons are native. The page reserves the
  // header's top right for them and sends presentation data only (header
  // height, #rrggbb colours); no page message minimises, maximises or closes.
  // Moving the window is native (app-region: drag), so header presses,
  // including Chromium's double-click sequence, send nothing. A stand-in
  // bridge records the calls the real app would get.
  const win = await launchBrowser({ label: 'app-shell-desktop', disableGpu: true });
  browsers.push(win);
  await size(win, 1240, 800);
  await win.send('Page.addScriptToEvaluateOnNewDocument', {
    source: `window.desktopCalls = []; window.refuseChrome = false;
      window.__noiseDesktop = { platform: 'windows',
        getState: async () => ({ servers: [{ url: 'https://bravo.example/client/', name: 'Bravo', lastUsed: 0 }], openServers: [] }),
        reportUnread: (counts) => window.desktopCalls.push({ cmd: 'reportUnread', payload: counts }),
        voiceKey: (key) => window.desktopCalls.push({ cmd: 'voiceKey', payload: key }),
        openServer: async (url, name) => { window.desktopCalls.push({ cmd: 'openServer', payload: { url, name } }); return true; },
        invoke: async (cmd, payload) => {
          window.desktopCalls.push({ cmd, payload: JSON.parse(JSON.stringify(payload ?? {})) });
          if (cmd === 'captionStyle' && window.refuseChrome) throw new Error('Unknown desktop command');
          return cmd === 'captionStyle' ? { custom: true, zoom: 1, captionReserve: 138 } : true;
        } };`,
  });
  await win.navigate(h.signInUrl('rik'));
  const lastStyle = "window.desktopCalls.filter(c => c.cmd === 'captionStyle').at(-1)?.payload";
  await waitFor(win, 'desktop chrome', `document.body.dataset.chrome === 'custom' && !${q('#panes')}.hidden && ${lastStyle}?.height === ${q('#channel-head')}.clientHeight`);
  assert.equal(await win.evaluate("document.querySelectorAll('.winctl, [data-win], .win-resize-top').length"), 0, 'no web caption buttons');
  const style = await win.evaluate(lastStyle);
  assert.equal(style.enabled, true);
  assert.equal(style.height, 51, 'caption height is the header height without its border');
  assert.deepEqual(Object.keys(style.colors).sort(), ['bg', 'closeBg', 'closeFg', 'fg', 'fgHover', 'fgInactive', 'focus', 'hoverBg', 'pressedBg']);
  for (const [k, v] of Object.entries(style.colors)) assert.match(v, /^#[0-9a-f]{6}$/, k);
  assert.equal(style.colors.closeBg, '#c62f2f', 'close hover is the live red');
  assert.equal(style.colors.closeFg, '#ffffff');
  assert.equal(style.colors.hoverBg, '#1f1f23');
  assert.equal(style.colors.focus, '#ffb562', 'focus ring colour for a focused caption button');
  // The header keeps the native buttons' corner clear.
  const reserve = await win.evaluate(`(() => {
    const members = ${q('#people .ctx-h')}, chat = ${q('#channel-head')};
    const head = members.checkVisibility() ? members : chat;
    const controls = [...head.querySelectorAll('button, .search, #people-heading, #roster-count')].filter(e => e.checkVisibility());
    const right = Math.max(...controls.map(e => e.getBoundingClientRect().right));
    return { free: innerWidth - right, padding: parseFloat(getComputedStyle(head).paddingRight),
      aligned: head.offsetHeight === 52 && head.offsetTop === chat.offsetTop &&
        (head === chat || chat.getBoundingClientRect().right === ${q('#people')}.getBoundingClientRect().left) };
  })()`);
  assert.ok(reserve.aligned, 'the rightmost header aligns with chat');
  assert.ok(reserve.free >= 3 * 46 + 8, 'header controls stop ' + reserve.free + 'px from the right edge');
  assert.ok(reserve.padding >= 3 * 46, 'header padding reserves ' + reserve.padding + 'px');
  // W198: the native buttons keep their size, so a zoomed page keeps more or
  // fewer of its own pixels clear.
  assert.equal(style.zoomAware, true);
  assert.deepEqual(await win.evaluate(`[173, 69, 138].map((px) => {
    window.dispatchEvent(new CustomEvent('noise-desktop-zoom', { detail: { zoom: 138 / px, captionReserve: px } }));
    const members = ${q('#people .ctx-h')}, head = members.checkVisibility() ? members : ${q('#channel-head')};
    return parseFloat(getComputedStyle(head).paddingRight) >= px && parseFloat(getComputedStyle(head).paddingRight) < px + 24;
  })`), [true, true, true]);
  assert.equal(await win.evaluate(`getComputedStyle(${q('#channel-head')}).appRegion`), 'drag');
  assert.equal(await win.evaluate(`getComputedStyle(${q('#head-search')}).appRegion`), 'no-drag');
  // Header presses, a double click and Alt+Space (handled natively by the
  // app through the WebView2 controller) send nothing.
  await win.evaluate(`(() => {
    window.desktopCalls.length = 0;
    const r = ${q('#channel-topic')}.getBoundingClientRect();
    const at = { bubbles: true, button: 0, isPrimary: true, clientX: r.left + 4, clientY: r.top + 4 };
    for (const type of ['pointerdown', 'pointerup', 'pointerdown', 'pointerup']) ${q('#channel-topic')}.dispatchEvent(new PointerEvent(type, { ...at, detail: 0 }));
    ${q('#channel-topic')}.dispatchEvent(new MouseEvent('dblclick', { ...at, detail: 2 }));
  })()`);
  await wait(100);
  for (const type of ['rawKeyDown', 'keyUp']) {
    await win.send('Input.dispatchKeyEvent', { type, modifiers: 1, key: ' ', code: 'Space', windowsVirtualKeyCode: 32, nativeVirtualKeyCode: 32 });
  }
  await wait(100);
  // An unrelated asynchronous unread sync may arrive during these input events.
  assert.deepEqual(await win.evaluate("window.desktopCalls.map(c => c.cmd).filter(cmd => cmd !== 'reportUnread')"), []);
  // A theme change resends the colours.
  await win.evaluate("document.body.dataset.theme = 'light'");
  await waitFor(win, 'light caption colours', `${lastStyle}?.colors.hoverBg === '#e6e6ea'`);
  await win.evaluate("document.body.dataset.theme = 'dark'");
  // An app that refuses custom chrome keeps its titlebar: the page drops the reserve.
  await win.evaluate("window.refuseChrome = true; window.dispatchEvent(new CustomEvent('noise-desktop-chrome', { detail: {} }))");
  await waitFor(win, 'native titlebar kept', `!document.body.dataset.chrome && ${q('#win-titlebar')}.hidden && parseFloat(getComputedStyle(${q('#channel-head')}).paddingRight) < 46`);

  // P8-M: every server opened in the app stays online in its own page. The
  // rail shows another open server's unread count and that it has voice;
  // the voice keys pressed here (no call on this server) go to it; joining
  // voice here notes the server voice left; this page's counts go to the app.
  const bravo = q('#server-list .server-mark[data-ctl="server:https://bravo.example"]');
  await waitFor(win, 'Bravo tile', `!!${bravo}`);
  assert.equal(await win.evaluate(`!!${bravo}.querySelector('.badge, .in-voice')`), false, 'not open: no status');
  await win.evaluate(`window.desktopCalls.length = 0; window.dispatchEvent(new CustomEvent('noise-desktop-servers', { detail: { openServers: [
    { url: location.origin + '/client/', shown: true, voice: false, dms: 0, mentions: 0 },
    { url: 'https://bravo.example/client/', shown: false, voice: true, dms: 1, mentions: 2 },
  ] } }))`);
  await waitFor(win, 'Bravo status', `${bravo}?.querySelector('.badge')?.textContent === '3' && !!${bravo}.querySelector('.in-voice svg')`);
  assert.equal(await win.evaluate(`${bravo}.getAttribute('aria-label')`), 'Bravo, 3 unread, in voice');
  assert.equal(await win.evaluate(`${bravo}.title`), 'Bravo · In voice');
  assert.equal(await win.evaluate(`${bravo}.classList.contains('unread')`), true);
  assert.equal(await win.evaluate('document.body.dataset.voiceElsewhere'), 'true');
  // The inbox lists Bravo by name with the unread DM count the app relays;
  // its row opens Bravo on its own inbox (#dms), in place when it is open.
  await click(win, '#rail-dms');
  const bravoRow = q('#inbox-list .inbox-server[data-origin="https://bravo.example"]');
  await waitFor(win, 'Bravo in the inbox', `${q('#inbox')}.checkVisibility() && ${bravoRow}?.querySelector('.inbox-context')?.textContent === '1 unread conversation'`);
  assert.equal(await win.evaluate(`${bravoRow}.querySelector('.channel-name').textContent`), 'Bravo');
  assert.equal(await win.evaluate(`${bravoRow}.hasAttribute('data-id')`), false, 'another server lends no conversation of its own');
  await win.evaluate('window.desktopCalls.length = 0');
  await click(win, '#inbox-list .inbox-server[data-origin="https://bravo.example"]');
  await waitFor(win, 'Bravo opened on its inbox', "window.desktopCalls.some(c => c.cmd === 'openServer' && c.payload.url === 'https://bravo.example/client/#dms')");
  await click(win, '#rail-dms');
  await waitFor(win, 'inbox closed', q('#inbox') + '.hidden');
  // Arriving with #dms (the app moving an open page there) opens the inbox
  // and leaves the address clean.
  await win.evaluate("location.hash = '#dms'");
  await waitFor(win, '#dms opens the inbox', `${q('#inbox')}.checkVisibility() && location.hash === ''`);
  await click(win, '#rail-dms');
  await waitFor(win, 'inbox closed again', q('#inbox') + '.hidden');
  const mark = await win.evaluate(`(() => { const r = ${bravo}.querySelector('.in-voice').getBoundingClientRect(), t = ${bravo}.getBoundingClientRect(); return { w: r.width, top: r.top - t.top, right: r.right - t.right }; })()`);
  assert.deepEqual(mark, { w: 18, top: -4, right: 4 }, 'voice mark sits on the tile corner');
  // The mute key (Ctrl Shift M) with no call here goes to Bravo's call.
  for (const type of ['rawKeyDown', 'keyUp']) {
    await win.send('Input.dispatchKeyEvent', { type, modifiers: 10, key: 'M', code: 'KeyM', windowsVirtualKeyCode: 77, nativeVirtualKeyCode: 77 });
  }
  await waitFor(win, 'mute handed on', "window.desktopCalls.some(c => c.cmd === 'voiceKey' && c.payload.action === 'toggle-mute')");
  assert.equal(await win.evaluate(`${q('#me-mute')}.getAttribute('aria-pressed')`), 'false', 'this server keeps its own mute');
  await win.evaluate("window.dispatchEvent(new CustomEvent('noise:unread', { detail: { dms: 7, mentions: 5 } }))");
  await waitFor(win, 'unread reported', "window.desktopCalls.some(c => c.cmd === 'reportUnread' && c.payload.dms === 7 && c.payload.mentions === 5)");
  await win.evaluate("window.dispatchEvent(new CustomEvent('noise-desktop-voice-moved', { detail: { from: 'Bravo' } }))");
  await waitFor(win, 'voice moved notice', `${q('#notice')}.classList.contains('is-shown') && ${q('#channel-description')}.textContent === 'Left voice on Bravo.'`);
  // Voice left Bravo: its mark goes and the keys stay here.
  await win.evaluate(`window.dispatchEvent(new CustomEvent('noise-desktop-servers', { detail: { openServers: [
    { url: 'https://bravo.example/client/', shown: false, voice: false, dms: 0, mentions: 0 },
  ] } }))`);
  await waitFor(win, 'Bravo status cleared', `!${bravo}.querySelector('.badge, .in-voice') && !document.body.dataset.voiceElsewhere`);

  // Guest join: a host that stays busy through the whole retry budget shows
  // the busy message; Join again then succeeds with the same stored join
  // secret (one membership, however many attempts). The host still busy for
  // the first session check after that join (whoami, when the store opens)
  // is asked again rather than shown as a failed join.
  const { invite } = await hostApi('jamie', 'account', { op: 'create_invite', expires_at: Math.floor(Date.now() / 1000) + 3600, max_uses: 1 });
  const guest = await launchBrowser({ label: 'app-shell-guest', disableGpu: true });
  browsers.push(guest);
  await size(guest, 1240, 800);
  await guest.send('Page.addScriptToEvaluateOnNewDocument', {
    source: `window.joinBodies = []; window.joinAnswers = []; window.joinBusy = true; window.whoamiBusy = 0; window.whoamiRefused = 0;
      const realFetch = window.fetch.bind(window);
      window.fetch = async (url, init) => {
        let command; try { command = JSON.parse(init?.body).request.command; } catch {}
        if (command?.op === 'join') {
          window.joinBodies.push(command);
          if (window.joinBusy) return new Response(JSON.stringify({ ok: false, error: 'server_busy' }), { status: 200, headers: { 'Content-Type': 'application/json' } });
          // The host's own answer, recorded for the test to wait on.
          try {
            const response = await realFetch(url, init);
            response.clone().json().then((b) => window.joinAnswers.push(b.ok ? 'ok' : String(b.error)), () => window.joinAnswers.push('unreadable'));
            return response;
          } catch (e) { window.joinAnswers.push('failed: ' + e.message); throw e; }
        }
        if (command?.op === 'whoami' && window.whoamiBusy > 0) {
          window.whoamiBusy--; window.whoamiRefused++;
          return new Response(JSON.stringify({ ok: false, error: 'server_busy' }), { status: 200, headers: { 'Content-Type': 'application/json' } });
        }
        return realFetch(url, init);
      };`,
  });
  await guest.navigate(h.origin + '/client/#' + h.pin + '.' + invite);
  // The invite page (work package 11) checks the link, then joins.
  await waitFor(guest, 'join form', q('#inv-card') + ".dataset.state === 'valid'");
  await guest.evaluate(`${q('#inv-name')}.value = 'Nova'; ${q('#inv-name')}.dispatchEvent(new Event('input')); ${q('#inv-form')}.requestSubmit(); void 0`);
  await waitFor(guest, 'busy after the retry budget', q('#inv-status') + ".textContent === 'The server is busy. Try again shortly.' && " + q('#inv-go') + ".textContent === 'Join'", 40000);
  assert.equal(await guest.evaluate('window.joinBodies.length'), 8, 'a join retries 8 times before showing busy');
  // Main's busy session check right after the join (whoami) still applies.
  await guest.evaluate(`window.joinBusy = false; window.whoamiBusy = 1; ${q('#inv-form')}.requestSubmit(); void 0`);
  // Event-driven, not a deadline on a loaded machine: the host answers the
  // join, then the attempt ends (the button comes back), signed in.
  await waitFor(guest, "the resubmitted join's answer", 'window.joinAnswers.length > 0', 120000);
  assert.deepEqual(await guest.evaluate('window.joinAnswers'), ['ok'], 'the host accepted the resubmitted join');
  await waitFor(guest, 'the join attempt to end', q('#inv-go') + ".textContent !== 'Joining…' || !document.querySelector('#panes').hidden", 120000);
  await waitFor(guest, 'guest joined on resubmit', "!document.querySelector('#panes').hidden", 5000)
    .catch(async (e) => { throw Error(e.message + ': ' + await guest.evaluate(q('#inv-status') + '.textContent')); });
  assert.equal(await guest.evaluate('window.whoamiRefused'), 1, 'the first session check after the join was refused busy');
  const joins = await guest.evaluate('window.joinBodies');
  assert.equal(joins.length, 9);
  assert.equal(new Set(joins.map((c) => c.join_secret)).size, 1, 'every attempt sends the same join secret');
  assert.ok(joins.every((c) => c.invite === invite && c.display_name === 'Nova'));

  console.log('app shell: ok');
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.close();
}
