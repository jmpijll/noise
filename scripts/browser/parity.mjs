// One behaviour on every client: links in place, counts in the title and on
// the app icon, the system's text menu, downloads, whole-screen privacy, the
// leave warning, older browsers' missing features and the installed web app.
//
//   node scripts/browser/parity.mjs [--binary path]
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, retryingApi, wait } from './util.mjs';

const at = process.argv.indexOf('--binary');
const { until, waitFor } = poller(100);
const ok = (name) => console.log('ok   ' + name);
installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: true, streaming: 'host', sessionFile: false,
  binary: at > 0 ? process.argv[at + 1] : undefined, log: () => {} });
const browsers = [];
const hostApi = retryingApi(h);
let sent = 0;
const say = (who, id, body) => hostApi(who, 'history', { op: 'send_message', channel_id: id, client_message_id: 'parity-' + process.pid + '-' + ++sent, body, upload_ids: [] });
const dm = async (from, to) => (await hostApi(from, 'account', { op: 'open_dm', member_id: h.members[to].member_id })).channel_id;
const signedIn = "!document.querySelector('#panes').hidden && !!document.querySelector('#feed .post')";
async function open(label, key, source) {
  const b = await launchBrowser({ label: 'parity-' + label, disableGpu: true });
  browsers.push(b);
  await b.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });

  await b.send('Page.addScriptToEvaluateOnNewDocument', { source });
  if (key) {
    await b.navigate(h.signInUrl(key));
    await waitFor(b, label + ' signed in', signedIn, 40000);
  }
  return b;
}
const { general } = h.channels;
const lounge = h.channels.lounge;
try {
  const b = await open('browser', 'jamie', `
    window.badges = [];
    navigator.setAppBadge = async n => { badges.push(n); };
    navigator.clearAppBadge = async () => { badges.push(0); };
    window.opened = 0;
    window.open = () => { opened++; return null; };
    // The browser's own handling of a click, seen after the page's.
    addEventListener('click', e => { const a = e.target.closest?.('a'); if (a) { window.linkTaken = e.defaultPrevented; e.preventDefault(); } });
  `);

  // ---- C02: a voice-room invite keeps its room
  const invite = 'https://noise.friends.invalid/client/#' + 'a'.repeat(64) + '.' + 'b'.repeat(43) + '~12';
  assert.equal(await b.evaluate(`{
    const was = window.open; let to = null;
    window.open = url => { to = url; return null; };
    document.querySelector('#add-server').click();
    document.querySelector('#server-address').value = ${JSON.stringify(invite)};
    document.querySelector('#open-server-form').requestSubmit();
    window.open = was; document.querySelector('#server-picker').close();
    to || document.querySelector('#picker-error').textContent;
  }`), invite);
  ok('Add a server keeps a voice-room invite');

  // ---- C11, B13: the Mac download without the server's own, a browser's limits
  assert.match(await b.evaluate(`{
    Object.defineProperty(navigator, 'userAgentData', { configurable: true, value: { platform: 'macOS' } });
    import('/client/mac-settings.mjs').then(m => m.macDownloadURL()).finally(() => delete navigator.userAgentData);
  }`), /^https:\/\/github\.com\/jmpijll\/noise\/releases\/download\/v[\d.]+(?:-rc\.\d+)?\/Noise-macOS-arm64\.zip$/);
  assert.deepEqual(await b.evaluate(`[...document.querySelectorAll('[name=share-bitrate]')].filter(i => !i.closest('label').hidden).map(i => i.value)`), ['0', '5', '10', '25']);
  ok('Mac download fallback; no bitrate a browser cannot send');

  // ---- D05: this server's links open here
  await say('mara', general, 'see ' + h.origin + '/client/#c=' + lounge + ' and https://example.com/#c=' + lounge);
  const link = (host) => `[...document.querySelectorAll('#feed .chat-link')].filter(a => a.href.startsWith('${host}') && a.hash === '#c=${lounge}').at(-1)`;
  await waitFor(b, 'the link message', link(h.origin) + ' && true');
  const press = (host, init = '{}') => b.evaluate(`window.linkTaken = null; ${link(host)}.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, ...${init} })); linkTaken`);
  assert.equal(await press(h.origin, '{ ctrlKey: true }'), false, 'Ctrl+click stays the browser’s');
  assert.equal(await press(h.origin, '{ metaKey: true }'), false, 'Cmd+click stays the browser’s');
  assert.equal(await press('https://example.com'), false, 'another site’s link stays the browser’s');
  assert.equal(await b.evaluate(q('#channel-name') + '.textContent'), 'general');
  assert.equal(await press(h.origin), true);
  await waitFor(b, 'the linked channel', q('#channel-name') + `.textContent !== 'general'`);
  assert.deepEqual(await b.evaluate('[location.pathname, location.hash, opened]'), ['/client/', '', 0]);
  await click(b, '#channels button[data-id="' + general + '"]');
  ok('links to this server open in place');

  // ---- C13: the tab title and the app icon
  await waitFor(b, 'general again', q('#channel-name') + `.textContent === 'general'`);
  await waitFor(b, 'no stale count', q('#rail-dm-badge') + ' && true');
  const count = `(n => Number(n))(document.title.match(/^\\((\\d+)\\)/)?.[1] ?? 0)`;
  const before = await b.evaluate(count);
  const rikDm = await dm('rik', 'jamie');
  await say('rik', rikDm, 'are you in tonight?');
  await waitFor(b, 'the title counts the DM', count + ' === ' + (before + 1));
  assert.equal(await b.evaluate('badges.at(-1)'), before + 1);
  assert.match(await b.evaluate('document.title'), /^\(\d+\) After Hours · Noise$/);
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: rikDm, mute: { minutes: 5 } });
  await waitFor(b, 'a muted DM leaves the count', count + ' === ' + before);
  assert.equal(await b.evaluate('badges.at(-1)'), before);
  ok('title and icon count what waits');

  // ---- W199: the system's menu in a text field, ours elsewhere
  const right = (sel) => b.evaluate(`(() => { const e = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 300, clientY: 300 });
    ${q(sel)}.dispatchEvent(e); const menu = document.querySelector('#context-menu'), message = document.querySelector('#message-menu');
    const labels = [menu, message].filter(m => m.matches(':popover-open')).flatMap(m => [...m.querySelectorAll('button')].map(x => x.textContent.trim()));
    for (const m of [menu, message]) if (m.matches(':popover-open')) m.hidePopover();
    return { ours: e.defaultPrevented, labels }; })()`);
  await b.evaluate(q('#message') + ".value = 'teh words'");
  assert.deepEqual(await right('#message'), { ours: false, labels: [] }, 'browser field');
  await b.evaluate('window.__noiseDesktop = {}');
  assert.ok((await right('#message')).labels.some(l => l.startsWith('Paste')), 'an older Windows app has no text menu of its own');
  await b.evaluate('window.__noiseDesktop = { systemTextMenu: true }');
  assert.deepEqual(await right('#message'), { ours: false, labels: [] }, 'Windows app with its own text menu');
  await b.evaluate("delete window.__noiseDesktop; document.querySelector('#message').value = ''");
  assert.ok((await right('#feed .post .post-main')).labels.length > 2, 'messages keep their menu');
  assert.deepEqual(await right('#entry-server, body'), { ours: true, labels: [] }, 'the page menu stays hidden');
  ok('text fields have the system menu');

  // Your own strip has your menu, not the channel list's.
  assert.deepEqual(await b.evaluate(`['#me-strip', '#user-name', '#navigation'].map(selector => {
    document.querySelector(selector).dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 90, clientY: 700 }));
    const menu = document.querySelector('#context-menu'), text = menu.textContent;
    menu.hidePopover();
    return [text.includes('Profile'), text.includes('Create channel')];
  })`), [[true, false], [true, false], [false, true]]);
  ok('right-click on your own strip');

  // ---- D02: a download stays in this tab
  assert.deepEqual(await b.evaluate(`import('/client/app.mjs').then(({ openImageLightbox }) => {
    const src = 'data:image/gif;base64,R0lGODlhAQABAAAAACw=', dl = document.querySelector('#lightbox-download'), seen = [];
    openImageLightbox({ src, title: 'cat', downloadUrl: src, downloadName: 'cat.gif' }); seen.push(dl.target, dl.download);
    document.querySelector('#image-lightbox').close();
    openImageLightbox({ src, title: 'cat', downloadUrl: 'https://example.com/cat.gif', external: true }); seen.push(dl.target, dl.hasAttribute('download'));
    document.querySelector('#image-lightbox').close();
    return seen;
  })`), ['', 'cat.gif', '_blank', false]);
  ok('Download opens no tab');

  // ---- A28: nothing to lose, nothing asked
  const leaving = "(() => { const e = new Event('beforeunload', { cancelable: true }); dispatchEvent(e); return e.defaultPrevented; })()";
  assert.equal(await b.evaluate(leaving), false);

  // ---- C08, A28, B14: Mara is in a call and shares a whole screen
  const mara = h.bots[0];
  await mara.evaluate(`
    localStorage.setItem('noise.notify.desktop.v1', 'on');
    window.notes = [];
    window.Notification = Object.assign(function (title, options) { notes.push(options.body); return { close() {} }; }, { permission: 'granted' });
    document.hasFocus = () => false;
    window.surface = 'monitor';
    const settingsOf = MediaStreamTrack.prototype.getSettings;
    MediaStreamTrack.prototype.getSettings = function () { return { ...settingsOf.call(this), ...(this.kind === 'video' ? { displaySurface: surface } : {}) }; };
    void 0`);
  assert.equal(await mara.evaluate(leaving), true, 'leaving would end the call');
  const maraDm = await dm('rik', 'mara');
  await say('rik', maraDm, 'a private word');
  await say('rik', h.channels.general, '@Mara look at this');
  await waitFor(mara, 'the mention notifies', "notes.some(n => n.startsWith('You were mentioned'))");
  await wait(500);
  assert.equal(await mara.evaluate("notes.some(n => n.includes('from Rik'))"), false, 'no DM on a shared screen');
  await mara.evaluate("surface = 'window'; notes.length = 0");
  await say('rik', maraDm, 'and another');
  await waitFor(mara, 'a shared window shows no notifications', "notes.some(n => n.includes('from Rik'))");
  ok('a whole shared screen keeps DMs private');
  const control = '#voice-room-' + lounge + ' [data-action=share-screen]';
  await click(mara, control);
  assert.equal(await mara.evaluate("!!document.querySelector('.sharing-menu:popover-open')"), true, 'the live icon opens Sharing');
  assert.equal(await mara.evaluate(q(control) + ".getAttribute('aria-pressed')"), 'true', 'and does not end the stream');
  ok('leave warning in a call; the live icon opens Sharing');

  // ---- D05: a link the app hands to an open page changes the hash, call and all
  await mara.evaluate(`document.querySelector('.sharing-menu').hidePopover(); window.stays = 1; location.hash = '#c=${h.channels.clips ?? general}'`);
  const heading = "document.querySelector('#channel-name').textContent";
  await waitFor(mara, 'the linked channel', heading + ` === '${h.channels.clips ? 'clips' : 'general'}'`);
  const seq = (await say('rik', general, 'the linked one'))?.message?.seq;
  if (seq) {
    await mara.evaluate(`location.hash = '#m=${general}.${seq}'`);
    await waitFor(mara, 'the linked message', heading + ` === 'general' && [...document.querySelectorAll('#feed .post')].some(p => p.textContent.includes('the linked one'))`);
  }
  assert.deepEqual(await mara.evaluate(`[window.stays, location.hash, !!document.querySelector('#voice-dock button'), document.querySelector('${control}').getAttribute('aria-pressed')]`), [1, '', true, 'true']);
  ok('a changed address opens the channel and message; the call and share go on' + (seq ? '' : ' (no message)'));

  // ---- W193: a browser share inside the Windows app holds itself while locked
  const tell = (type) => mara.evaluate(`dispatchEvent(new CustomEvent('noise-desktop-lifecycle', { detail: { type: '${type}' } }))`);
  const notice = "document.querySelector('.stream-toast[data-kind=mac-pause]')";
  const resumeShown = notice + "?.querySelector('.mac-resume:not([hidden])')";
  const badge = `[...document.querySelectorAll('.voice-stage .tile-live-pill')].map(e => e.textContent).join()`;
  await b.evaluate(`document.querySelector('#voice-room-${lounge} button').click()`);
  await waitFor(b, 'the stream as live', badge + " === 'LIVE'");
  await mara.evaluate(`window.sent = []; window.enabledSetter = Object.getOwnPropertyDescriptor(MediaStreamTrack.prototype, 'enabled');
    Object.defineProperty(MediaStreamTrack.prototype, 'enabled', { ...enabledSetter, set(on) { if (this.kind === 'video') sent.push(on); enabledSetter.set.call(this, on); } }); void 0`);
  // The app stops the share and reloads the page unless this confirms it.
  await mara.evaluate(`window.told = []; window.__noiseDesktop = { reportBrowserShare: state => told.push([state.active, state.canPause, state.paused]) }; void 0`);
  await tell('sleep'); await tell('lock'); await tell('wake');
  assert.deepEqual(await mara.evaluate('[told[0], told.every(t => t[2])]'), [[true, true, true], true], 'the app hears at once that it is paused');
  assert.deepEqual(await mara.evaluate(`[!!${notice}, !!${resumeShown}, sent.every(on => on === false) && sent.length > 0]`), [true, false, true], 'held at once, still locked');
  await waitFor(b, 'viewers see the pause', badge + " === 'PAUSED'");
  await tell('unlock');
  assert.deepEqual(await mara.evaluate(`[/^Resume /.test(${resumeShown}?.textContent), sent.includes(true)]`), [true, false], 'only Resume sends it again');
  // Locked again while Resume is on its way.
  await mara.evaluate(`${resumeShown}.click(); dispatchEvent(new CustomEvent('noise-desktop-lifecycle', { detail: { type: 'lock' } }))`);
  await wait(800);
  assert.deepEqual(await mara.evaluate(`[!!${notice}, sent.includes(true)]`), [true, false]);
  assert.equal(await b.evaluate(badge), 'PAUSED');
  await tell('unlock');
  await mara.evaluate(resumeShown + '.click()');
  await waitFor(b, 'viewers see it live again', badge + " === 'LIVE'");
  assert.deepEqual(await mara.evaluate(`[!!${notice}, sent.at(-1), told.at(-1)]`), [false, true, [true, true, false]]);
  await mara.evaluate('delete window.__noiseDesktop; void 0');
  ok('a browser share pauses on lock and waits for Resume');

  // ---- D01, D07: an older Safari or Firefox
  const old = await open('older', 'theo', `
    delete AbortSignal.any;
    delete Element.prototype.checkVisibility;
    const supports = CSS.supports.bind(CSS);
    CSS.supports = (...a) => a[0] !== 'field-sizing' && supports(...a);
    addEventListener('DOMContentLoaded', () => {
      const s = document.createElement('style'); s.textContent = 'textarea { field-sizing: fixed !important; }'; document.head.append(s);
    });
  `);
  assert.deepEqual(old.pageErrors, []);
  assert.deepEqual(await old.evaluate(`(() => {
    const box = document.createElement('div'); box.style.visibility = 'hidden'; document.body.append(box);
    const a = new AbortController(), any = AbortSignal.any([a.signal, new AbortController().signal]);
    const live = !any.aborted; a.abort('why');
    const seen = [document.querySelector('#message').checkVisibility(), box.checkVisibility(), box.checkVisibility({ visibilityProperty: true }), live, any.aborted, any.reason, AbortSignal.any([a.signal]).aborted];
    box.remove(); return seen; })()`), [true, true, false, true, true, 'why', true]);
  const height = (sel) => old.evaluate(q(sel) + '.offsetHeight');
  const type = (sel, text) => old.evaluate(`(() => { const f = ${q(sel)}; f.value = ${JSON.stringify(text)}; f.dispatchEvent(new Event('input', { bubbles: true })); })()`);
  const one = await height('#message');
  await type('#message', 'one\ntwo\nthree\nfour');
  assert.ok(await height('#message') >= one + 40, 'the message box grows');
  await type('#message', 'line\n'.repeat(200));
  assert.ok(await height('#message') <= 0.41 * 800, 'up to its limit');
  assert.ok(await old.evaluate("(f => f.scrollHeight > f.clientHeight)(document.querySelector('#message'))"));
  await old.evaluate(q('#message') + ".value = ''");
  assert.equal(await height('#message'), one, 'and shrinks when emptied by the page');
  await type('#message', '');
  ok('older browsers: visibility, abort signals and growing text boxes');

  // ---- C03, D03, D14: the Mac app's servers, without a second rail
  const mac = await open('mac', 'rik', `
    window.asked = [];
    const list = [{ origin: 'https://other.invalid', name: 'Other', dms: 2, mentions: 0, voice: false, sharing: false }];
    window.noiseMac = { features: ['servers', 'voiceKey', 'liveInputSwitch'], request: async (method, value) => {
      asked.push([method, value]);
      return method === 'servers' ? list : method === 'outputName' ? 'Speakers' : method === 'notificationState' ? { enabled: false, offered: true } : true;
    } };
    window.__noiseDesktop = { saveSession: async () => true, loadSession: async () => null, clearSession: async () => true, discardExpiredSession: async () => true };
  `);
  await waitFor(mac, 'the Mac servers', "window.NoiseShell.otherServers().length === 1");
  assert.deepEqual(await mac.evaluate(`{
    const shell = window.NoiseShell, before = shell.otherServers();
    dispatchEvent(new CustomEvent('noise-mac', { detail: { type: 'servers', servers: [{ origin: 'https://other.invalid', name: 'Other', dms: 3 }, { origin: 'https://third.invalid', name: 'Third', dms: 0 }] } }));
    shell.openServerInbox('https://other.invalid');
    [before, shell.otherServers().map(s => s.dms), document.querySelectorAll('#server-list .server-mark').length, asked.find(a => a[0] === 'openServer')[1]];
  }`), [[{ origin: 'https://other.invalid', name: 'Other', dms: 2 }], [3, 0], 1, { url: 'https://other.invalid/client/#dms' }]);
  await waitFor(mac, 'the counts go to the app', "asked.some(a => a[0] === 'reportUnread' && Number.isInteger(a[1].dms) && Number.isInteger(a[1].mentions))");
  assert.equal(typeof await mac.evaluate("asked.find(a => a[0] === 'reportUnread')[1].unread"), 'boolean', 'and whether anything is unread');
  assert.doesNotMatch(await mac.evaluate('document.title'), /^\(/, 'the Dock has the count');
  await mac.evaluate("dispatchEvent(new CustomEvent('noise-mac', { detail: { type: 'voice-moved', from: 'Other' } })); dispatchEvent(new CustomEvent('noise-mac', { detail: { type: 'action', action: 'settings' } }))");
  await waitFor(mac, 'Settings from the menu bar', q('#settings-editor') + '.open');
  assert.equal(await mac.evaluate(leaving), false, 'the app asks for itself');
  ok('Mac servers, counts and menu');

  // ---- W170, W193 on Windows: a locked PC pauses the share until Resume
  const windows = await open('windows', 'jules', `
    window.resumed = [];
    window.__noiseDesktop = { platform: 'windows',
      getState: async () => ({ nativeShareAvailable: true, streaming: { version: 1, codecs: ['h264'], encoder: 'NVENC' } }),
      startNativeShare: async () => ({ shareId: 'n1' }), stopNativeShare: async () => {}, updateNativeShare: async () => ({ state: 'ready' }), retireShares: async () => {},
      resumeNativeShare: async o => { resumed.push(o.shareId); if (window.sourceGone) throw Error('Restore the shared window before resuming.'); } };
  `);
  const paused = await windows.evaluate(`(async () => {
    const [{ ScreenShare }, { sharingMenu }] = await Promise.all([import('/client/screen-share.mjs'), import('/client/streaming.mjs')]);
    const share = window.testShare = new ScreenShare({ cancel: new AbortController(), host: async () => ({ tracks: [] }) }, undefined, () => ({ pin: 'p', session: 's' }));
    share.room = () => ({ name: 'Lounge', tracks: [], members: new Map(), streaming: false });
    share.memberId = () => 1; share.draw = () => {}; share.said = []; share.announce = text => share.said.push(text);
    share.active = { channel: 5, live: true, nativePending: true, nativeReady: true, startId: 's', nativeId: 'n1', title: 'Code', mutedAudio: 'app',
      options: { preset: 'Auto', audioMode: 'off', fps: 60, bitrate: 15, resolution: 1440, codec: 'h264' } };
    const tell = (state, canResume) => dispatchEvent(new CustomEvent('noise-desktop-share', { detail: { shareId: 'n1', startId: 's', state, paused: state === 'paused', canResume, reason: 'lock' } }));
    const toast = () => document.querySelector('.stream-toast[data-kind=mac-pause]');
    const resume = () => toast()?.querySelector('.mac-resume');
    const seen = [];
    tell('paused', false);
    seen.push(toast()?.querySelector('b, strong, div').textContent.includes('Sharing paused'), resume().hidden);
    tell('paused', true);
    seen.push(resume().hidden, resume().textContent);
    window.sourceGone = true; resume().click(); await new Promise(r => setTimeout(r));
    seen.push(share.said.at(-1), !!toast());
    window.sourceGone = false;
    const from = document.querySelector('#message'); sharingMenu(share, from);
    const row = [...share.menu.querySelectorAll('button')].find(b => b.textContent.startsWith('Resume Code'));
    seen.push(!!row); row.click(); await new Promise(r => setTimeout(r));
    tell('live', false);
    seen.push(resumed.length, !!toast(), share.active.mutedAudio, share.active.status.startsWith('Sharing via'));
    tell('paused', false); share.stop();
    seen.push(!!toast());
    return seen;
  })()`);
  assert.deepEqual(paused, [true, true, false, 'Resume Code', 'Restore the shared window before resuming.', true, true, 2, false, 'app', true, false]);
  ok('a paused Windows share waits for Resume');

  // ---- W201: the installed web app keeps the account
  const app = await open('installed', null, `const media = window.matchMedia.bind(window);
    window.matchMedia = query => query === '(display-mode: standalone)' ? Object.assign(new EventTarget(), { matches: true, media: query }) : media(query);`);
  await app.navigate(h.origin + '/client/');
  await waitFor(app, 'sign in', q('#login') + '?.checkVisibility()');
  assert.equal(await app.evaluate(q('#login-remember-field') + '.checkVisibility()'), false, 'no checkbox');
  await app.evaluate(`${q('#username')}.value = 'jamie'; ${q('#password')}.value = ${JSON.stringify(h.password)}; ${q('#login')}.requestSubmit(); void 0`);
  await waitFor(app, 'installed app signed in', signedIn);
  assert.equal(await app.evaluate("import('/client/device-session.mjs').then(m => m.loadRememberedSession()).then(s => s.status)"), 'valid');

  const tab = await open('tab', null, '');
  await tab.navigate(h.origin + '/client/');
  await waitFor(tab, 'a browser tab asks', q('#login-remember-field') + '?.checkVisibility()');
  assert.equal(await tab.evaluate(q('#login-remember') + '.checked'), false);
  ok('the installed web app remembers without asking');
  for (const page of browsers) assert.deepEqual(page.pageErrors, [], page.label);
  console.log('parity: ok');
} finally {
  await Promise.all(browsers.map(x => x.close().catch(() => {})));
  await h.close();
}
