// Windows app bridge (src/desktop/mod.rs BRIDGE_JS), WP8 v1 streaming API:
// evaluate the injected script in a fake page and check that it exposes the
// full API the client tests for (src/browser/screen-share.mjs), that the
// picker opens and a source is chosen only from a user gesture in the
// top-level page, and the IPC payload shapes.
// Run: node scripts/test-desktop-bridge.mjs (no browser, no window).
import assert from 'node:assert/strict';
import fs from 'node:fs';

const rust = fs.readFileSync(new URL('../src/desktop/mod.rs', import.meta.url), 'utf8');
const match = rust.match(/const BRIDGE_JS: &str = r#"([\s\S]*?)"#;/);
assert.ok(match, 'BRIDGE_JS not found');
const source = match[1];

function install(top, origin = 'https://server.example', mediaDevices) {
  const posted = [];
  const win = { ipc: { postMessage: (m) => posted.push(JSON.parse(m)) } };
  win.top = top || win;
  const nav = { userActivation: { isActive: false }, mediaDevices };
  new Function('window', 'navigator', 'location', source)(win, nav, { origin });
  return { bridge: win.__noiseDesktop, posted, nav, win };
}

{
  const { win, bridge, posted } = install();
  const build = '0123456789abcdef';
  win.document = { querySelector: selector => selector === 'meta[name="noise-build"]' ? { content: build } : null };
  const session = { token: 'temporary', pin: 'a'.repeat(64) };
  const saved = bridge.saveSession(session);
  assert.deepEqual(posted[0].payload, { session: JSON.stringify(session), build });
  bridge.__resolve(posted[0].id, true, true, posted[0].doc);
  assert.equal(await saved, true);
  bridge.cacheOfflineClient('fedcba9876543210');
  assert.deepEqual(posted[1], { id: 0, cmd: 'cacheOfflineClient', payload: { build: 'fedcba9876543210' } });
}

const { bridge, posted, nav } = install();
const launcher = install(null, 'http://noise.localhost');
for (const name of ['getLocalIdentity', 'backupNoiseId', 'chooseNoiseIdBackup', 'restoreNoiseId', 'cancelNoiseIdRestore']) {
  assert.equal(bridge[name], undefined, name + ' must stay off server pages');
  assert.equal(typeof launcher.bridge[name], 'function', name);
}
await assert.rejects(launcher.bridge.backupNoiseId('sample'), /click/);
await assert.rejects(launcher.bridge.chooseNoiseIdBackup(), /click/);
assert.deepEqual(launcher.posted, []);
const api = ['getState', 'startNativeShare', 'stopNativeShare', 'resumeNativeShare', 'openSharePicker', 'closeSharePicker',
  'listShareSources', 'selectShareSource', 'updateNativeShare', 'cancelShareUpdate', 'retireShares'];
for (const name of api) assert.equal(typeof bridge[name], 'function', name);
assert.equal(bridge.systemTextMenu, false, 'W199/N1b I9: starts false until WebView2 registers ContextMenuRequested');

await assert.rejects(bridge.prepareUpdate('2.1.0'), /click/);
await assert.rejects(bridge.resumeNativeShare({ shareId: 'n1' }), /click/);
await assert.rejects(bridge.openSharePicker(), /click/);
await assert.rejects(bridge.selectShareSource('p', '1'), /click/);
await assert.rejects(bridge.capturePttKey(), /click/);
await assert.rejects(bridge.captureHotkey({ allowModifiers: true }), /click/);
await assert.rejects(bridge.openExternal('https://example.com'), /click/);
assert.equal(posted.length, 0, 'nothing posted without a gesture');

nav.userActivation.isActive = true;
bridge.openSharePicker();
bridge.selectShareSource('p', '3');
bridge.listShareSources('p');
bridge.closeSharePicker('p');
bridge.stopNativeShare({ startId: 's' });
bridge.stopNativeShare();
bridge.updateNativeShare({ shareId: 'x', requestId: 'r', change: 'audio' });
bridge.cancelShareUpdate({ shareId: 'x', requestId: 'r' });
bridge.retireShares();
bridge.retireShares({ keepShareId: 'n1' });
bridge.capturePttKey();
bridge.captureHotkey({ allowModifiers: true });
bridge.openExternal('https://example.com');
bridge.prepareUpdate('2.1.0');
bridge.installUpdate('2.1.0');
assert.deepEqual(posted.map(({ cmd, payload }) => [cmd, payload]), [
  ['openSharePicker', {}],
  ['selectShareSource', { pickerId: 'p', id: '3' }],
  ['listShareSources', { pickerId: 'p' }],
  ['closeSharePicker', { pickerId: 'p' }],
  ['stopNativeShare', { startId: 's' }],
  ['stopNativeShare', {}],
  ['updateNativeShare', { shareId: 'x', requestId: 'r', change: 'audio' }],
  ['cancelShareUpdate', { shareId: 'x', requestId: 'r' }],
  // Sign-out or a lost room in place retires the document's native state.
  ['retireNativeShares', {}],
  // A share live in a room the page keeps goes on.
  ['retireNativeShares', { keepShareId: 'n1' }],
  ['capturePttKey', {}],
  ['captureHotkey', { allowModifiers: true }],
  ['openExternal', { url: 'https://example.com' }],
  ['prepareUpdate', { version: '2.1.0' }],
  ['installUpdate', { version: '2.1.0' }],
]);
assert.ok(posted.every((m, i) => m.id === i + 1), 'call IDs count up');

// Several servers open at once (P8-M): unread counts and voice keys handed
// on to the server in voice are fire-and-forget (no call ID).
posted.length = 0;
bridge.reportUnread({ dms: 1, mentions: 2 });
bridge.reportBrowserShare(true);
bridge.reportBrowserShare({ active: true, screen: true, canPause: true, paused: true });
bridge.notify({ title: 'Noise', body: 'New message', channelId: 7, kind: 'dm' });
bridge.voiceKey({ ptt: true });
bridge.voiceKey({ action: 'toggle-mute' });
assert.deepEqual(posted.map(({ id, cmd, payload }) => [id, cmd, payload]), [
  [0, 'reportUnread', { dms: 1, mentions: 2 }],
  [0, 'reportBrowserShare', { active: true }],
  [0, 'reportBrowserShare', { active: true, screen: true, canPause: true, paused: true }],
  [0, 'notify', { title: 'Noise', body: 'New message', channelId: 7, kind: 'dm' }],
  [0, 'voiceKey', { ptt: true }],
  [0, 'voiceKey', { action: 'toggle-mute' }],
]);

// A frame never opens the picker, captures global keys, or opens external URLs, even with a gesture.
const frame = install({});
frame.nav.userActivation.isActive = true;
await assert.rejects(frame.bridge.openSharePicker(), /click/);
await assert.rejects(frame.bridge.resumeNativeShare({ shareId: 'n1' }), /click/);
await assert.rejects(frame.bridge.capturePttKey(), /click/);
await assert.rejects(frame.bridge.captureHotkey({ allowModifiers: true }), /click/);
await assert.rejects(frame.bridge.openExternal('https://example.com'), /click/);
frame.bridge.reportBrowserShare(true);
assert.equal(frame.posted.length, 0);

// A hidden server can remain loaded. A start retired on that page must
// settle, even if a replacement document has reused the same numeric ID.
const hidden = install(), replacement = install();
const started = hidden.bridge.startNativeShare({startId:'a'});
const unrelated = replacement.bridge.startNativeShare({startId:'b'});
const {id,doc} = hidden.posted[0];
assert.equal(id, replacement.posted[0].id);
replacement.bridge.__resolve(id, false, 'Document retired', doc);
hidden.bridge.__resolve(id, false, 'Document retired', doc);
await assert.rejects(started, /Document retired/);
replacement.bridge.__resolve(id, true, {shareId:'b1'}, replacement.posted[0].doc);
assert.deepEqual(await unrelated, {shareId:'b1'});

// Restoring a server's microphone and clipboard prompts needs a click in
// the top-level page (the app also requires that page shown and in front).
{
  const page = install();
  await assert.rejects(page.bridge.resetSitePermissions(), /click/);
  const sub = install({});
  sub.nav.userActivation.isActive = true;
  await assert.rejects(sub.bridge.resetSitePermissions(), /click/);
  assert.equal(page.posted.length + sub.posted.length, 0);
  page.nav.userActivation.isActive = true;
  page.bridge.resetSitePermissions();
  assert.deepEqual(page.posted.map(({ cmd, payload }) => [cmd, payload]), [['resetSitePermissions', {}]]);
}

// An expired sign-in is discarded by its token alone (no Noise ID unlink),
// without a gesture: it happens when the page finds the deadline passed.
{
  const page = install();
  page.bridge.discardExpiredSession('expired-token');
  page.bridge.discardExpiredSession({ token: 'not-a-string' });
  assert.deepEqual(page.posted.map(({ cmd, payload }) => [cmd, payload]), [
    ['discardExpiredSession', { token: 'expired-token' }],
    ['discardExpiredSession', { token: '' }],
  ]);
}

// A joining or reconnecting page can block Setup without claiming a call.
{
  const page = install();
  const reports = [{ connected: false, busy: true }, { connected: false, busy: false }, { connected: false }];
  for (const state of reports) page.bridge.reportVoiceState(state);
  assert.deepEqual(page.posted, reports.map(payload => ({ id: 0, cmd: 'reportVoiceState', payload })));
}

// Resuming a paused native share needs a click in the top-level page.
{
  const page = install();
  page.nav.userActivation.isActive = true;
  page.bridge.resumeNativeShare({ shareId: 'n1' });
  assert.deepEqual(page.posted.map(({ cmd, payload }) => [cmd, payload]), [['resumeNativeShare', { shareId: 'n1' }]]);
}

// The new cross-platform setting uses the existing serialized preference write.
{
  const page = install();
  await assert.rejects(page.bridge.setStartAtLogin(true), /click/);
  page.nav.userActivation.isActive = true;
  const enabled = page.bridge.setStartAtLogin(true);
  assert.equal(page.posted.length, 1);
  const { cmd, payload, id, doc } = page.posted[0];
  assert.deepEqual([cmd, payload], ['setPrefs', { launchOnStartup: true }]);
  page.bridge.__resolve(id, true, { launchOnStartup: true }, doc);
  assert.equal(await enabled, true);
}

// A stalled page runs its lock handler before the queued retry script.
{
  const { bridge, posted, win } = install();
  const actions = [];
  win.dispatchEvent = e => actions.push(e.detail.action);
  const retry = () => bridge.__retryBrowserShare();
  bridge.reportBrowserShare({ active: true, canPause: true });
  bridge.reportBrowserShare({ active: true, canPause: true, paused: true });
  retry();
  assert.equal(posted.at(-1).payload.paused, true);
  bridge.reportBrowserShare(false);
  retry();
  assert.equal(posted.at(-1).payload.active, false);
  assert.deepEqual(actions, []);
  bridge.reportBrowserShare(true);
  retry();
  assert.deepEqual(actions, ['stop-browser-share']);
}

// Execute the exact final WebView2 query with a newer report held in
// transit. The host still sees a live share for both pause and stop.
{
  const { bridge, posted, win } = install();
  const script = rust.match(/const BROWSER_SHARE_PROBE: &str = "([^"]+)";/)?.[1];
  assert.ok(script, 'missing final WebView2 share check');
  const evaluate = new Function('window', 'return (' + script + ')');
  const answer = () => JSON.stringify(evaluate(win)); // WebView2 ResultAsJson
  bridge.reportBrowserShare({ active: true, canPause: true });
  assert.equal(answer(), 'true');
  const inFlight = [];
  win.ipc.postMessage = raw => inFlight.push(JSON.parse(raw));
  bridge.reportBrowserShare({ active: true, canPause: true, paused: true });
  assert.equal(answer(), 'false');
  bridge.reportBrowserShare(false);
  assert.equal(answer(), 'false');
  assert.equal(posted.length, 1);
  assert.equal(posted[0].payload.paused, false);
  assert.equal(inFlight.length, 2);
  bridge.reportBrowserShare({ active: true, canPause: false, paused: true });
  assert.equal(answer(), 'true', 'a legacy page must stop');
}

// Cover initial and replacement picks, including rollback and overlapping
// monitor tracks. No media or native windows are involved.
{
  let resolve, reject;
  const devices = {
    getDisplayMedia() {
      assert.equal(this, devices);
      return new Promise((ok, fail) => { resolve = ok; reject = fail; });
    },
  };
  const { posted } = install(null, undefined, devices);
  const privacy = () => posted.filter(m => m.cmd === 'browserCapturePrivacy').map(m => m.payload.held);
  const pick = async kind => {
    const pending = devices.getDisplayMedia();
    assert.equal(privacy().at(-1), true, 'held synchronously before picker settles');
    const track = Object.assign(new EventTarget(), {
      getSettings: () => ({ displaySurface: kind }),
      stop() { this.stopped = true; },
    });
    resolve({ getVideoTracks: () => [track] });
    assert.equal((await pending).getVideoTracks()[0], track);
    return track;
  };
  await pick('window');
  assert.deepEqual(privacy(), [true, false]);
  const first = await pick('monitor');
  const next = await pick(undefined);
  first.stop();
  assert.equal(first.stopped, true);
  assert.equal(privacy().at(-1), true, 'unknown replacement is still protected');
  next.dispatchEvent(new Event('ended'));
  next.stop();
  assert.deepEqual(privacy(), [true, false, true, false]);
  const cancelled = devices.getDisplayMedia();
  reject(Error('cancelled'));
  await assert.rejects(cancelled, /cancelled/);
  assert.deepEqual(privacy().slice(-2), [true, false]);
}

// N14: check copy shown by the Windows shell, excluding developer logs.
const nativeText = file => fs.readFileSync(new URL('../src/desktop/' + file, import.meta.url), 'utf8');
const copy = [
  source, nativeText('launcher.html'), nativeText('dialog.rs'),
  ...rust.split('\n').filter(line => /reply\(pages, false,|error: "|json!\("/.test(line)),
  ...['tray.rs', 'hotkeys.rs', 'config.rs', 'gateway.rs', 'identity_signer.rs', 'identity_backup.rs',
    'updater.rs', 'reachability.rs'].flatMap(file => nativeText(file).replace(/\blog_line\([\s\S]*?\);/g, '')
      .split('\n').filter(line => !/log::line/.test(line)
        && /(?:Err\(|_err\(|Error::|^\s*"|format!\(|detail:|\.ok_or\()/.test(line))),
].join('\n').replace(/^\s*\/\/.*$/gm, '');
assert.doesNotMatch(copy, /\b(?:could not|cannot|unable to|please|failed to|push to talk|successfully)\b|(?:>|["'])OK(?:<|["'])/i);
assert.match(copy, /Couldn’t open /);
assert.match(copy, /Can’t reach the server/);

console.log('desktop bridge: 20 checks passed');
