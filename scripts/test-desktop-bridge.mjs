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

function install(top, origin = 'https://server.example') {
  const posted = [];
  const win = { ipc: { postMessage: (m) => posted.push(JSON.parse(m)) } };
  win.top = top || win;
  const nav = { userActivation: { isActive: false } };
  new Function('window', 'navigator', 'location', source)(win, nav, { origin });
  return { bridge: win.__noiseDesktop, posted, nav };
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
const api = ['getState', 'startNativeShare', 'stopNativeShare', 'openSharePicker', 'closeSharePicker',
  'listShareSources', 'selectShareSource', 'updateNativeShare', 'cancelShareUpdate', 'retireShares'];
for (const name of api) assert.equal(typeof bridge[name], 'function', name);

await assert.rejects(bridge.prepareUpdate('2.1.0'), /click/);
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
bridge.voiceKey({ ptt: true });
bridge.voiceKey({ action: 'toggle-mute' });
assert.deepEqual(posted.map(({ id, cmd, payload }) => [id, cmd, payload]), [
  [0, 'reportUnread', { dms: 1, mentions: 2 }],
  [0, 'reportBrowserShare', { active: true }],
  [0, 'voiceKey', { ptt: true }],
  [0, 'voiceKey', { action: 'toggle-mute' }],
]);

// A frame never opens the picker, captures global keys, or opens external URLs, even with a gesture.
const frame = install({});
frame.nav.userActivation.isActive = true;
await assert.rejects(frame.bridge.openSharePicker(), /click/);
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

console.log('desktop bridge: 12 checks passed');
