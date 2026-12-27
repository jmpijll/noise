// The Windows app's launcher (src/desktop/launcher.html) with the app's
// bridge replaced by a fake, in a headless browser (P8-M): servers open in
// the app stay online while the launcher is shown, so their rows say so,
// Escape returns to the one shown last, a status change from the
// app redraws the list, and adding a server still goes to `openServer`.
// The Noise ID backup and restore dialog (W115 A) is the second test;
// guidance for the Noise ID records the app keeps is the third.
// Run: node --test --test-isolation=none scripts/test-desktop-launcher.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import { launchBrowser } from './browser/cdp.mjs';

const LAUNCHER = fs.readFileSync(new URL('../src/desktop/launcher.html', import.meta.url), 'utf8');
function launcherServer() {
  const assets = new Map([
    ['/tokens.css', 'src/browser/tokens.css'],
    ['/client.css', 'src/browser/client.css'],
    ['/Figtree-Variable.woff2', 'assets/fonts/figtree/Figtree-Variable.woff2'],
    ...['Regular', 'Medium', 'SemiBold'].map(weight => ['/JetBrainsMono-' + weight + '.woff2', 'assets/fonts/jetbrains-mono/JetBrainsMono-' + weight + '.woff2']),
  ]);
  return http.createServer((req, res) => {
    const asset = assets.get(req.url);
    res.setHeader('Content-Type', !asset ? 'text/html; charset=utf-8' : asset.endsWith('.css') ? 'text/css' : 'font/woff2');
    res.end(asset ? fs.readFileSync(new URL('../' + asset, import.meta.url)) : LAUNCHER);
  });
}
const FAKE = `window.calls = [];
window.state = {
  version: '2.0.0-test',
  servers: [
    { url: 'https://alpha.example/client/', name: 'Alpha', lastUsed: 2 },
    { url: 'https://bravo.example/client/', name: 'Bravo', lastUsed: 1 },
    { url: 'https://charlie.example/client/', name: 'Charlie', lastUsed: 0 },
  ],
  openServers: [
    { url: 'https://alpha.example/client/', shown: false, voice: true, dms: 0, mentions: 0 },
    { url: 'https://bravo.example/client/', shown: false, voice: false, dms: 1, mentions: 0 },
  ],
};
window.__noiseDesktop = {
  platform: 'windows',
  invoke: async (method, args) => { calls.push([method, args.url]); },
  getState: async () => { calls.push(['getState']); return JSON.parse(JSON.stringify(state)); },
  openServer: async (url, name) => { calls.push(['openServer', url, name]); return { url }; },
  removeServer: async (url) => { calls.push(['removeServer', url]); },
  checkUpdates: async () => ({ updateAvailable: false, current: '2.0.0-test' }),
  openExternal: () => {},
};`;

test('launcher with servers open in the app', { timeout: 60000 }, async () => {
  const server = launcherServer();
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const browser = await launchBrowser({ label: 'launcher' });
  const waitFor = async (what, expression) => {
    for (let i = 0; i < 100; i++) {
      if (await browser.evaluate(expression).catch(() => false)) return;
      await new Promise((r) => setTimeout(r, 30));
    }
    assert.fail(`${what}: ${expression} / ${browser.pageErrors.slice(-2).join(', ')}`);
  };
  const rows = "[...document.querySelectorAll('.server-main')].map(e => e.title)";
  const more = "document.querySelectorAll('.server-row .icon-button')";
  const remove = i => more + '[' + i + "].click(); document.getElementById('remove-item').click()";
  try {
    await browser.send('Page.addScriptToEvaluateOnNewDocument', { source: FAKE });
    await browser.navigate(`http://127.0.0.1:${server.address().port}/`);
    await waitFor('rows', "document.querySelectorAll('.server-row').length === 3");
    assert.deepEqual(await browser.evaluate(rows), [
      'Alpha · https://alpha.example/client/ · In call',
      'Bravo · https://bravo.example/client/ · Online · 1 unread',
      'Charlie · https://charlie.example/client/',
    ]);
    assert.equal(await browser.evaluate("document.getElementById('back')"), null);
    assert.equal(await browser.evaluate("document.querySelector('.badge:not([hidden])').textContent"), '1');
    assert.equal(await browser.evaluate("document.querySelector('.server-url').textContent"), 'alpha.example');
    assert.equal(await browser.evaluate("document.fonts.ready.then(() => document.fonts.check('14px Figtree') && document.fonts.size >= 4)"), true);
    await browser.evaluate("document.querySelector('.server-main[aria-current]').click()");
    await waitFor('current row', "calls.some((c) => c[0] === 'openServer' && c[1] === 'https://bravo.example/client/')");
    // Escape does the same.
    await browser.evaluate("calls.length = 0; document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))");
    await waitFor('escape', "calls.some((c) => c[0] === 'openServer' && c[1] === 'https://bravo.example/client/')");
    // The app's status event redraws: voice moved to Bravo, Alpha closed.
    await browser.evaluate(`state.openServers = [{ url: 'https://bravo.example/client/', shown: false, voice: true, dms: 0, mentions: 0 }];
      window.dispatchEvent(new CustomEvent('noise-desktop-servers', { detail: { openServers: state.openServers } }))`);
    await waitFor('redrawn', `${rows}[1] === 'Bravo · https://bravo.example/client/ · In call'`);
    assert.deepEqual(await browser.evaluate(rows), [
      'Alpha · https://alpha.example/client/',
      'Bravo · https://bravo.example/client/ · In call',
      'Charlie · https://charlie.example/client/',
    ]);
    // Removing a server also clears its sign-in. Escape must not switch
    // servers and the initially focused action must be safe on Enter.
    await browser.evaluate("calls.length = 0; " + more + "[1].click()");
    assert.equal(await browser.evaluate("document.activeElement.id"), 'remove-item');
    await browser.evaluate("Object.assign(state.openServers[0], {sharing:true, mentions:110}); dispatchEvent(new CustomEvent('noise-desktop-servers'))");
    await waitFor('sharing', rows + "[1].endsWith('Sharing screen · 110 unread')");
    assert.equal(await browser.evaluate("document.activeElement.id"), 'remove-item');
    assert.equal(await browser.evaluate("document.querySelector('.badge:not([hidden])').textContent"), '99+');
    await browser.evaluate("document.dispatchEvent(new KeyboardEvent('keydown', { key:'Escape' }))");
    assert.equal(await browser.evaluate("document.activeElement === " + more + "[1]"), true);
    assert.equal(await browser.evaluate("calls.some(c=>c[0]==='openServer')"), false);
    await browser.evaluate(remove(1));
    assert.equal(await browser.evaluate("calls.some(c=>c[0]==='removeServer')"), false);
    assert.equal(await browser.evaluate("document.activeElement.textContent"), 'Cancel');
    assert.match(await browser.evaluate("document.querySelector('dialog').textContent"), /Bravo.*sign-in/s);
    const press = async (key, code) => {
      for (const type of ['keyDown','keyUp']) await browser.send('Input.dispatchKeyEvent', {
        type, key, code:key, windowsVirtualKeyCode:code, text:key === 'Enter' && type === 'keyDown' ? '\r' : '',
      });
    };
    await press('Escape', 27);
    await waitFor('dialog dismissed', "!document.querySelector('dialog[open]')");
    assert.equal(await browser.evaluate("calls.some(c=>c[0]==='openServer')"), false);
    await browser.evaluate(remove(1));
    await press('Enter', 13);
    await waitFor('cancelled on Enter', "!document.querySelector('dialog[open]')");
    assert.equal(await browser.evaluate("calls.some(c=>c[0]==='removeServer')"), false);
    await browser.evaluate(`window.__noiseDesktop.removeServer = async url => {
      calls.push(['removeServer',url]); throw Error('Can’t save ' + 'x'.repeat(250));
    }; ${remove(1)}; document.querySelector('#remove-confirm').click()`);
    await waitFor('failed removal', "document.querySelector('#error').textContent.includes('Can’t save')");
    assert.deepEqual(await browser.evaluate("calls.filter(c=>c[0]==='removeServer')"), [['removeServer','https://bravo.example/client/']]);
    assert.equal(await browser.evaluate("getComputedStyle(document.querySelector('#error')).userSelect"), 'text');
    assert.equal(await browser.evaluate("document.querySelector('#error').scrollWidth <= document.querySelector('#error').clientWidth"), true);
    await browser.evaluate(`window.__noiseDesktop.removeServer = async url => {
      state.servers = state.servers.filter(s=>s.url!==url);
    }; ${remove(2)}; document.querySelector('#remove-confirm').click()`);
    await waitFor('removed and ready for an invite', "document.querySelectorAll('.server-row').length===2 && document.activeElement.id === 'server-input'");
    // Adding a server still goes to the app; with none open there is no Back.
    await browser.evaluate(`calls.length = 0; state.openServers = [];
      window.dispatchEvent(new CustomEvent('noise-desktop-servers', { detail: { openServers: [] } }))`);
    await waitFor('no current row', "!document.querySelector('.server-main[aria-current]')");
    await browser.evaluate(`state.loadProblems = [{name:'Alpha', url:state.servers[0].url, message:'HTTP 502', retryIn:5, automatic:true}];
      state.settingsProblem = {detail:'Can’t read settings', savingPaused:true};
      dispatchEvent(new CustomEvent('noise-desktop-servers'))`);
    await waitFor('load notice', "document.querySelector('#notices').textContent.includes('HTTP 502')");
    assert.match(await browser.evaluate("document.querySelector('#notices').textContent"), /Saving paused.*Retrying automatically in 5 s/s);
    await browser.evaluate("document.querySelector('#notices button').click()");
    await waitFor('retry only Alpha', "calls.some(c=>c[0]==='retryServer' && c[1]==='https://alpha.example/client/')");
    await browser.evaluate(`state.loadProblems = []; state.settingsProblem = null;
      dispatchEvent(new CustomEvent('noise-desktop-servers'))`);
    await waitFor('recovered', "!document.querySelector('#notices').textContent");
    await browser.evaluate(`document.getElementById('server-input').value = 'noise.example.org';
      document.getElementById('add-form').requestSubmit()`);
    await waitFor('add', "calls.some((c) => c[0] === 'openServer' && c[1] === 'noise.example.org')");
    // C19: an unsaved external launch URL prefills the input for confirmation
    // without connecting automatically.
    await browser.evaluate(`calls.length = 0;
      window.dispatchEvent(new CustomEvent('noise-desktop-prefill', { detail: { url: 'https://invite.example/client/#abc.def' } }))`);
    await waitFor('prefill', "document.getElementById('server-input').value === 'https://invite.example/client/#abc.def'");
    assert.equal(await browser.evaluate("calls.some((c) => c[0] === 'openServer')"), false, 'prefill never auto-connects');
    await browser.evaluate("calls.length = 0; document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))");
    await new Promise((r) => setTimeout(r, 100));
    assert.equal(await browser.evaluate("calls.filter((c) => c[0] === 'openServer').length"), 0, 'Escape with nothing open does nothing');
    await browser.evaluate(`
      window.__noiseDesktop.checkUpdates = async () => window.offer;
      window.__noiseDesktop.prepareUpdate = async v => { calls.push(['prepare', v]); return !!window.approve; };
      window.__noiseDesktop.installUpdate = async v => { calls.push(['install', v]); return true; };
      window.__noiseDesktop.openExternal = async url => { calls.push(['external', url]); };`);
    const url = 'https://demo.example/download/Noise-Setup.exe';
    const check = offer => browser.evaluate(`window.offer = ${JSON.stringify({updateAvailable:true,...offer})}; document.getElementById('check-update').click()`);
    await check({source:'host',latest:'2.0.1',canInstall:false,url:'javascript:void(0)'});
    await waitFor('unsafe links refused', "document.querySelector('#update-note').textContent.includes('Check again later')");
    for (const [offer, label] of [
      [{source:'host',latest:'2.0.1',url,host:{url,origin:'https://demo.example'}}, 'Download from this server'],
      [{source:'github',latest:'2.0.1+ui.2',url:'https://github.com/jmpijll/noise/releases/tag/v2.0.1+ui.2'}, 'Open GitHub releases'],
    ]) {
      await check({...offer,canInstall:false});
      await waitFor('manual download', `document.querySelector('#check-update').textContent === '${label}'`);
      await browser.evaluate("document.getElementById('check-update').click()");
      await waitFor('external download', `calls.some(c=>c[0]==='external' && c[1]==='${offer.url}')`);
      assert.equal(await browser.evaluate("calls.some(c=>c[0]==='prepare' || c[0]==='install')"),false);
    }
    await check({source:'github',latest:'2.0.1',canInstall:true});
    await waitFor('install offered', "document.querySelector('#check-update').textContent.includes('2.0.1')");
    await browser.evaluate("document.getElementById('check-update').click()");
    await waitFor('cancelled', "document.querySelector('#update-note').textContent.includes('cancelled')");
    await browser.evaluate("window.approve = true; state.openServers = [{voice:true}]; document.getElementById('check-update').click()");
    await waitFor('busy', "document.querySelector('#update-note').textContent.includes('Finish your call')");
    assert.equal(await browser.evaluate("calls.some(c=>c[0]==='install')"), false);
    await browser.evaluate("state.openServers = []; document.getElementById('check-update').click()");
    await waitFor('installed', "calls.some(c=>c[0]==='install' && c[1]==='2.0.1')");
    // W245: the 480 px minimum desktop at 150% page zoom. Long names
    // stay in the row, the menu follows focus and a stale question closes.
    await browser.send('Emulation.setDeviceMetricsOverride', { width: 320, height: 320, deviceScaleFactor: 1.5, mobile: false });
    await browser.evaluate("state.servers = Array.from({length:24}, (_,i) => ({name:'Long name '.repeat(15)+i,url:'https://test'+i+'.example/client/'})); dispatchEvent(new Event('noise-desktop-servers'))");
    await waitFor('many servers', "document.querySelectorAll('.server-row').length === 24");
    await browser.evaluate(more + "[23].focus()");
    await press('Enter', 13);
    await waitFor('keyboard menu', "document.activeElement.id === 'remove-item'");
    assert.equal(await browser.evaluate("(() => {const r=document.getElementById('row-menu').getBoundingClientRect();return r.left>=8 && r.top>=8 && r.bottom<=innerHeight-8 && r.right<=innerWidth-8 && document.scrollingElement.scrollWidth<=innerWidth})()"), true);
    await press('Enter', 13);
    await waitFor('safe default', "document.activeElement.id === 'remove-cancel'");
    await browser.evaluate("state.servers.pop(); dispatchEvent(new Event('noise-desktop-servers'))");
    await waitFor('stale question gone', "!document.querySelector('.remove-dialog').open");
    assert.equal(await browser.evaluate("calls.some(c=>c[0]==='removeServer' && c[1].includes('test23'))"), false);
    assert.deepEqual(browser.pageErrors, []);
  } finally {
    await browser.close();
    server.close();
  }
});

// Noise ID backup and restore (W115 A) against a fake bridge: the launcher
// sends a passphrase only in the call that needs it, never stores or logs
// it, clears it on close, keeps Cancel and Escape safe and returns focus.
const ID_FAKE = `window.calls = [];
window.logs = [];
for (const k of ['log', 'info', 'warn', 'error', 'debug']) {
  const real = console[k];
  console[k] = (...a) => { logs.push(a.map(String).join(' ')); real.apply(console, a); };
}
window.replies = {};
const reply = (m) => {
  const r = (replies[m] || []).shift();
  return typeof r === 'function' ? r() : Promise.resolve(r);
};
window.state = {
  version: '2.0.0-test',
  servers: [],
  openServers: [],
  noiseId: { present: true, fingerprint: '0123 4567 89AB' },
};
window.__noiseDesktop = {
  platform: 'windows',
  invoke: async (m, a) => { calls.push([m, a]); },
  getState: async () => { calls.push(['getState']); return JSON.parse(JSON.stringify(state)); },
  openServer: async (url) => { calls.push(['openServer', url]); },
  removeServer: async () => {},
  checkUpdates: async () => ({ updateAvailable: false, current: '2.0.0-test' }),
  openExternal: () => {},
};
if (!location.search.includes('legacy')) Object.assign(window.__noiseDesktop, {
  backupNoiseId: (passphrase) => { calls.push(['backupNoiseId', passphrase]); return reply('backup'); },
  chooseNoiseIdBackup: () => { calls.push(['chooseNoiseIdBackup']); return reply('choose'); },
  restoreNoiseId: (o) => { calls.push(['restoreNoiseId', o]); return reply('restore'); },
  cancelNoiseIdRestore: async (token) => { calls.push(['cancelNoiseIdRestore', token]); },
});`;

test('launcher Noise ID backup and restore', { timeout: 90000 }, async () => {
  const server = launcherServer();
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const base = `http://127.0.0.1:${server.address().port}/`;
  const browser = await launchBrowser({ label: 'launcher-id' });
  const ev = (x) => browser.evaluate(x);
  const waitFor = async (what, expression) => {
    for (let i = 0; i < 100; i++) {
      if (await ev(expression).catch(() => false)) return;
      await new Promise((r) => setTimeout(r, 30));
    }
    assert.fail(`${what}: ${expression} / ${browser.pageErrors.slice(-2).join(', ')}`);
  };
  const press = async (key, code) => {
    for (const type of ['keyDown', 'keyUp']) await browser.send('Input.dispatchKeyEvent', {
      type, key, code: key, windowsVirtualKeyCode: code, text: key === 'Enter' && type === 'keyDown' ? '\r' : '',
    });
  };
  const type = async (text) => { await browser.send('Input.insertText', { text }); };
  const focused = () => ev("document.activeElement.id || document.activeElement.textContent");
  const open = () => ev("document.querySelector('.id-dialog').open");
  const step = () => ev("document.querySelector('.id-dialog [data-step]:not([hidden])')?.dataset.step || ''");
  const of = (m) => ev(`calls.filter(c => c[0] === '${m}')`);
  // Nothing in the page spills sideways and an open dialog fits the window.
  const fits = async () => {
    const r = await ev(`(() => {
      const se = document.scrollingElement, out = [];
      if (se.scrollWidth > se.clientWidth) out.push('page');
      for (const el of document.querySelectorAll('.card *, .id-dialog[open] *')) {
        if (!el.offsetParent || el.closest('svg')) continue;
        if (el.scrollWidth > el.clientWidth + 1 && getComputedStyle(el).overflowX === 'visible' && el.clientWidth) out.push(el.id || el.className || el.tagName);
      }
      const d = document.querySelector('.id-dialog[open]');
      if (d) {
        const b = d.getBoundingClientRect();
        if (b.left < 0 || b.top < 0 || b.right > innerWidth || b.bottom > innerHeight) out.push('dialog');
      }
      return out;
    })()`);
    assert.deepEqual(r, []);
  };
  const SECRET = 'correct horse battery staple';
  try {
    await browser.send('Emulation.setDeviceMetricsOverride', { width: 820, height: 560, deviceScaleFactor: 1, mobile: false });
    await browser.send('Page.addScriptToEvaluateOnNewDocument', { source: ID_FAKE });

    // An app without the native side keeps the launcher as it was.
    await browser.navigate(base + '?legacy');
    await waitFor('legacy', "document.getElementById('version').textContent === 'Noise 2.0.0-test'");
    assert.equal(await ev("document.getElementById('noise-id').hidden"), true);

    // Default empty launcher: no servers, the ID section under them.
    await browser.navigate(base);
    await waitFor('section', "!document.getElementById('noise-id').hidden");
    assert.equal(await focused(), 'server-input');
    assert.equal(await ev("document.getElementById('noise-id').open"), false);
    await ev("document.querySelector('#noise-id summary').click()");
    assert.equal(await ev("document.getElementById('id-print').textContent"), 'On this PC: 0123 4567 89AB');
    assert.deepEqual(await ev("[...document.querySelectorAll('#noise-id button')].map(b => b.textContent)"),
      ['Back up…', 'Restore…']);
    await fits();

    // Back up: Escape cancels and returns focus without calling the app.
    await ev("document.getElementById('id-backup').focus(); document.getElementById('id-backup').click()");
    assert.equal(await open(), true);
    assert.equal(await step(), 'backup');
    assert.equal(await focused(), 'id-pass');
    assert.match(await ev("document.querySelector('.id-dialog').textContent"), /A forgotten passphrase can’t be recovered/);
    await fits();
    await type(SECRET);
    await press('Escape', 27);
    await waitFor('closed', "!document.querySelector('.id-dialog').open && document.activeElement.id === 'id-backup'");
    assert.equal(await ev("document.getElementById('id-pass').value"), '');
    assert.deepEqual(await of('backupNoiseId'), []);
    assert.deepEqual(await of('openServer'), [], 'Escape in the dialog is not Back');

    // Checks before the app is asked: length, then the confirmation.
    await ev("document.getElementById('id-backup').click()");
    await type('short');
    await press('Enter', 13);
    assert.equal(await focused(), 'id-pass2', 'Enter moves to an empty confirmation');
    await press('Enter', 13);
    assert.match(await ev("document.getElementById('id-error').textContent"), /at least 12/);
    assert.equal(await ev("document.getElementById('id-pass').getAttribute('aria-invalid')"), 'true');
    assert.equal(await focused(), 'id-pass');
    await type(SECRET);
    await ev("document.getElementById('id-pass2').focus()");
    await type(SECRET + '!');
    await press('Enter', 13);
    assert.match(await ev("document.getElementById('id-error').textContent"), /do not match/);
    assert.equal(await focused(), 'id-pass2');
    assert.deepEqual(await of('backupNoiseId'), []);

    // The Save dialog dismissed keeps everything; a native error shows in
    // the dialog; the app's own length rule wins.
    await ev(`document.getElementById('id-pass2').value = ${JSON.stringify(SECRET)};
      replies.backup = [{ status: 'cancelled' }, () => Promise.reject(new Error('Disk is full')), { status: 'weak-passphrase', minLength: 16 }]`);
    await ev("document.getElementById('id-save').click()");
    await waitFor('cancelled', "calls.filter(c => c[0] === 'backupNoiseId').length === 1 && !document.getElementById('id-save').disabled");
    assert.equal(await open(), true);
    assert.equal(await ev("document.getElementById('id-error').textContent"), '');
    assert.equal(await ev("document.getElementById('id-pass').value"), SECRET);
    await ev("document.getElementById('id-save').click()");
    await waitFor('native error', "document.getElementById('id-error').textContent === 'Disk is full'");
    assert.equal(await open(), true);
    await ev("document.getElementById('id-save').click()");
    await waitFor('weak', "document.getElementById('id-error').textContent.includes('at least 16')");
    assert.equal(await focused(), 'id-pass');

    // While the app's dialog is up, controls wait and Escape does nothing.
    await ev("replies.backup = [() => new Promise(r => { window.finishBackup = r; })]; document.getElementById('id-save').click()");
    await waitFor('busy', "document.querySelector('.id-dialog').getAttribute('aria-busy') === 'true'");
    assert.equal(await ev("[...document.querySelectorAll('.id-dialog button, .id-dialog input')].every(e => e.disabled)"), true);
    await press('Escape', 27);
    assert.equal(await open(), true, 'Escape waits for the app');
    await ev("finishBackup({ status: 'saved', fileName: 'Noise ID backup.noiseid' })");
    await waitFor('saved', "!document.querySelector('.id-dialog').open && document.activeElement.id === 'id-backup'");
    assert.equal(await ev("document.getElementById('id-note').textContent"), 'Backup saved as Noise ID backup.noiseid. Keep a copy somewhere other than this PC.');
    assert.equal(await focused(), 'id-backup');
    assert.deepEqual((await of('backupNoiseId')).map(c => c[1]), [SECRET, SECRET, SECRET, SECRET]);

    // Restore: choose a file first; cancel and a bad file keep the step.
    await ev("replies.choose = [{ status: 'cancelled' }, { status: 'invalid-file' }, { status: 'chosen', token: 't1', fileName: 'A very long backup file name that keeps going past the edge of the dialog ' + 'x'.repeat(80) + '.noiseid' }]");
    await ev("document.getElementById('id-restore').click()");
    assert.equal(await step(), 'choose');
    assert.equal(await ev("document.getElementById('id-title').textContent"), 'Restore your Noise ID');
    assert.equal(await focused(), 'id-choose');
    assert.match(await ev("document.getElementById('id-summary').textContent"), /only your Noise ID. Accounts and messages stay on each server/);
    assert.equal(await ev("document.getElementById('id-note').hidden"), true);
    await waitFor('choose cancelled', "calls.filter(c => c[0] === 'chooseNoiseIdBackup').length === 1 && !document.getElementById('id-choose').disabled");
    assert.equal(await step(), 'choose');
    await ev("document.getElementById('id-choose').click()");
    await waitFor('bad file', "document.getElementById('id-error').textContent.includes('not a Noise ID backup')");
    await ev("document.getElementById('id-choose').click()");
    await waitFor('unlock', "document.querySelector('[data-step=unlock]:not([hidden])')");
    assert.equal(await focused(), 'id-rpass');
    await fits();

    // Passphrase: empty, wrong, then a different ID already on this PC.
    await press('Enter', 13);
    assert.match(await ev("document.getElementById('id-error').textContent"), /Enter the passphrase/);
    assert.deepEqual(await of('restoreNoiseId'), []);
    await ev(`replies.restore = [{ status: 'wrong-passphrase' },
      { status: 'replace-required', current: 'AB12 CD34 EF56', incoming: '0123 4567 89AB' }]`);
    await type('wrong guess');
    await press('Enter', 13);
    await waitFor('wrong', "document.getElementById('id-error').textContent.includes('does not open')");
    assert.equal(await focused(), 'id-rpass');
    await type(SECRET);
    await press('Enter', 13);
    await waitFor('replace', "document.querySelector('[data-step=replace]:not([hidden])')");
    assert.equal(await ev("document.getElementById('id-title').textContent"), 'Replace the Noise ID on this PC?');
    assert.equal(await focused(), 'id-keep', 'the safe choice has focus');
    assert.equal(await ev("document.getElementById('id-current').textContent + ' / ' + document.getElementById('id-incoming').textContent"), 'AB12 CD34 EF56 / 0123 4567 89AB');
    await fits();
    // Enter on the focused safe button keeps the current ID.
    await press('Enter', 13);
    await waitFor('kept', "!document.querySelector('.id-dialog').open && document.activeElement.id === 'id-restore'");
    assert.deepEqual((await of('restoreNoiseId')).map(c => c[1]), [
      { token: 't1', passphrase: 'wrong guess', replace: false },
      { token: 't1', passphrase: SECRET, replace: false },
    ]);
    assert.deepEqual(await of('cancelNoiseIdRestore'), [['cancelNoiseIdRestore', 't1']]);
    assert.equal(await ev("document.getElementById('id-rpass').value"), '');

    // An expired file goes back to choosing; then replace and restore.
    await ev(`replies.choose = [{ status: 'chosen', token: 't2', fileName: 'backup.noiseid' }, { status: 'chosen', token: 't3', fileName: 'backup.noiseid' }];
      replies.restore = [{ status: 'expired' }, { status: 'replace-required', current: 'AB12', incoming: '0123' }, { status: 'restored', fingerprint: '0123 4567 89AB' }];
      document.getElementById('id-restore').click()`);
    await waitFor('unlock 2', "document.querySelector('[data-step=unlock]:not([hidden])')");
    await type(SECRET);
    await press('Enter', 13);
    await waitFor('expired', "document.getElementById('id-error').textContent.includes('Choose the backup file again')");
    assert.equal(await step(), 'choose');
    await ev("document.getElementById('id-choose').click()");
    await waitFor('unlock 3', "document.querySelector('[data-step=unlock]:not([hidden])')");
    assert.equal(await ev("document.getElementById('id-rpass').value"), '');
    await type(SECRET);
    await press('Enter', 13);
    await waitFor('replace 2', "document.querySelector('[data-step=replace]:not([hidden])')");
    await ev("calls.length = 0; state.noiseId = { present: true, fingerprint: '0123 4567 89AB' }; document.getElementById('id-replace').click()");
    await waitFor('restored', "!document.querySelector('.id-dialog').open");
    assert.deepEqual((await of('restoreNoiseId')).map(c => c[1]), [{ token: 't3', passphrase: SECRET, replace: true }]);
    assert.deepEqual(await of('cancelNoiseIdRestore'), [], 'a used file is not cancelled');
    await waitFor('reloaded', "calls.some(c => c[0] === 'getState')");
    assert.equal(await ev("document.getElementById('id-note').textContent"), 'Noise ID restored: 0123 4567 89AB.');

    // No ID yet: backup is unavailable, restore stays.
    await ev("state.noiseId = { present: false }; dispatchEvent(new CustomEvent('noise-desktop-servers'))");
    await waitFor('no id', "document.getElementById('id-backup').disabled");
    assert.equal(await ev("document.getElementById('id-print').textContent"), 'No Noise ID on this PC yet.');
    assert.equal(await ev("document.getElementById('id-restore').disabled"), false);

    // Damaged local ID: never claims absent, disables backup, uses existing
    // replace confirmation flow, keeps safe choice focused, and reports copy kept.
    await ev("state.noiseId = { present: true, damaged: true }; dispatchEvent(new CustomEvent('noise-desktop-servers'))");
    await waitFor('damaged id', "document.getElementById('id-print').textContent.includes('damaged')");
    assert.equal(await ev("document.getElementById('id-backup').disabled"), true);
    assert.equal(await ev("document.getElementById('id-restore').disabled"), false);
    assert.doesNotMatch(await ev("document.getElementById('id-print').textContent"), /No Noise ID on this PC yet/);
    await fits();
    await ev(`calls.length = 0;
      replies.choose = [{ status: 'chosen', token: 'td1', fileName: 'recovery.noiseid' }, { status: 'chosen', token: 'td2', fileName: 'recovery.noiseid' }];
      replies.restore = [
        { status: 'replace-required', current: 'Damaged file', currentDamaged: true, incoming: '0123 4567 89AB' },
        { status: 'replace-required', current: 'Damaged file', currentDamaged: true, incoming: '0123 4567 89AB' },
        { status: 'restored', fingerprint: '0123 4567 89AB', preservedDamaged: true },
      ];
      document.getElementById('id-restore').click()`);
    await waitFor('unlock damaged', "document.querySelector('[data-step=unlock]:not([hidden])')");
    await type(SECRET);
    await press('Enter', 13);
    await waitFor('replace damaged', "document.querySelector('[data-step=replace]:not([hidden])')");
    assert.equal(await focused(), 'id-keep', 'safe choice still focused first for damaged replace');
    assert.match(await ev("document.getElementById('id-desc-replace').textContent"), /damaged.*copy of the damaged file will be kept/i);
    assert.equal(await ev("document.getElementById('id-current').textContent + ' / ' + document.getElementById('id-incoming').textContent"), 'Damaged file / 0123 4567 89AB');
    assert.equal(await ev("document.getElementById('id-current').classList.contains('id-print')"), false);
    await fits();
    await press('Enter', 13);
    await waitFor('damaged keep cancelled', "!document.querySelector('.id-dialog').open && document.activeElement.id === 'id-restore'");
    assert.deepEqual(await of('cancelNoiseIdRestore'), [['cancelNoiseIdRestore', 'td1']]);
    // Confirming damaged replacement installs backup and restores normal state.
    await ev("calls.length = 0; document.getElementById('id-restore').click()");
    await waitFor('unlock damaged 2', "document.querySelector('[data-step=unlock]:not([hidden])')");
    await type(SECRET);
    await press('Enter', 13);
    await waitFor('replace damaged 2', "document.querySelector('[data-step=replace]:not([hidden])')");
    await ev("calls.length = 0; state.noiseId = { present: true, fingerprint: '0123 4567 89AB' }; document.getElementById('id-replace').click()");
    await waitFor('restored damaged', "!document.querySelector('.id-dialog').open");
    assert.deepEqual((await of('restoreNoiseId')).map(c => c[1]), [{ token: 'td2', passphrase: SECRET, replace: true }]);
    assert.deepEqual(await of('cancelNoiseIdRestore'), []);
    await waitFor('recovered state', "!document.getElementById('id-backup').disabled");
    assert.equal(await ev("document.getElementById('id-note').textContent"), 'Noise ID restored: 0123 4567 89AB. A copy of the damaged file was kept.');
    assert.equal(await ev("document.getElementById('id-print').textContent"), 'On this PC: 0123 4567 89AB');
    // Subsequent normal replace restores normal description and monospace styling.
    await ev(`calls.length = 0;
      replies.choose = [{ status: 'chosen', token: 'tn1', fileName: 'other.noiseid' }];
      replies.restore = [{ status: 'replace-required', current: '0123 4567 89AB', incoming: 'FACE B00C 1234' }];
      document.getElementById('id-restore').click()`);
    await waitFor('unlock normal after damaged', "document.querySelector('[data-step=unlock]:not([hidden])')");
    await type(SECRET);
    await press('Enter', 13);
    await waitFor('replace normal after damaged', "document.querySelector('[data-step=replace]:not([hidden])')");
    assert.match(await ev("document.getElementById('id-desc-replace').textContent"), /Restoring replaces your current Noise ID/);
    assert.equal(await ev("document.getElementById('id-current').classList.contains('id-print')"), true);
    await press('Escape', 27);
    await waitFor('closed normal replace', "!document.querySelector('.id-dialog').open");

    // Unreadable local ID (unrelated IO error): neither absent nor damaged; restore shows error.
    await ev("state.noiseId = { present: true, unreadable: true }; dispatchEvent(new CustomEvent('noise-desktop-servers'))");
    await waitFor('unreadable id', "document.getElementById('id-print').textContent === 'Couldn’t read the Noise ID on this PC.'");
    assert.equal(await ev("document.getElementById('id-backup').disabled"), true);
    assert.equal(await ev("document.getElementById('id-restore').disabled"), false);
    await ev(`replies.choose = [{ status: 'chosen', token: 'tu1', fileName: 'b.noiseid' }];
      replies.restore = [() => Promise.reject(new Error('Couldn’t read the local Noise ID file.'))];
      document.getElementById('id-restore').click()`);
    await waitFor('unlock unreadable', "document.querySelector('[data-step=unlock]:not([hidden])')");
    await type(SECRET);
    await press('Enter', 13);
    await waitFor('unreadable error', "document.getElementById('id-error').textContent === 'Couldn’t read the local Noise ID file.'");
    assert.equal(await step(), 'unlock');
    await press('Escape', 27);
    await waitFor('closed unreadable', "!document.querySelector('.id-dialog').open");

    // Escape in the dialog never switches servers, with servers open.
    await ev(`state.servers = [{ url: 'https://alpha.example/client/', name: 'Alpha' }];
      state.openServers = [{ url: 'https://alpha.example/client/' }]; dispatchEvent(new CustomEvent('noise-desktop-servers'))`);
    await waitFor('current row', "document.querySelector('.server-main[aria-current]')");
    await ev("calls.length = 0; replies.choose = [{status:'cancelled'}]; document.getElementById('id-restore').click()");
    await press('Escape', 27);
    await waitFor('closed 2', "!document.querySelector('.id-dialog').open");
    assert.deepEqual(await of('openServer'), []);

    // A page hide clears a typed passphrase.
    await ev(`replies.choose = [{ status: 'chosen', token: 't4', fileName: 'b.noiseid' }];
      document.getElementById('id-restore').click()`);
    await waitFor('unlock 4', "document.querySelector('[data-step=unlock]:not([hidden])')");
    await type(SECRET);
    await ev("dispatchEvent(new PageTransitionEvent('pagehide'))");
    await waitFor('hidden', "!document.querySelector('.id-dialog').open && document.getElementById('id-rpass').value === ''");
    await waitFor('dropped', "calls.some(c => c[0] === 'cancelNoiseIdRestore' && c[1] === 't4')");

    // The passphrase went only to the app's calls: not stored, logged or
    // left in the page.
    assert.equal(await ev("localStorage.length + sessionStorage.length"), 0);
    assert.equal(await ev(`logs.some(l => l.includes(${JSON.stringify(SECRET)}))`), false);
    assert.equal(await ev(`document.documentElement.outerHTML.includes(${JSON.stringify(SECRET)})`), false);
    assert.equal(await ev(`[...document.querySelectorAll('input')].some(i => i.value.includes(${JSON.stringify(SECRET)}))`), false);
    assert.equal(await ev("document.cookie"), '');
    assert.deepEqual(browser.pageErrors, []);
  } finally {
    await browser.close();
    server.close();
  }
});

// Noise ID records (W115): the app reports the server links and home
// conversation history it keeps on this PC, and saved addresses that are the
// same server. The launcher explains each state, offers only the existing
// Remove dialog as an action and never offers to delete or reset a record.
test('launcher Noise ID record guidance', { timeout: 60000 }, async () => {
  const server = launcherServer();
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const browser = await launchBrowser({ label: 'launcher-id-records' });
  const ev = (x) => browser.evaluate(x);
  const waitFor = async (what, expression) => {
    for (let i = 0; i < 100; i++) {
      if (await ev(expression).catch(() => false)) return;
      await new Promise((r) => setTimeout(r, 30));
    }
    assert.fail(`${what}: ${expression} / ${browser.pageErrors.slice(-2).join(', ')}`);
  };
  const notices = () => ev("[...document.querySelectorAll('#id-notices .notice')].map(n => ({ title: n.querySelector('strong').textContent, detail: n.querySelector('.detail').textContent, actions: [...n.querySelectorAll('button')].map(b => b.textContent) }))");
  const set = (records) => ev(`state.noiseId = { present: true, fingerprint: '0123 4567 89AB', records: ${JSON.stringify(records)} };
    dispatchEvent(new CustomEvent('noise-desktop-servers'))`);
  const ok = { serverLinks: 'ok', routeHistory: 'ok', recovered: [], conflicts: [] };
  const fits = async () => assert.deepEqual(await ev(`(() => {
    const se = document.scrollingElement, out = [];
    if (se.scrollWidth > se.clientWidth) out.push('page');
    for (const el of document.querySelectorAll('#id-notices *')) {
      if (el.scrollWidth > el.clientWidth + 1 && getComputedStyle(el).overflowX === 'visible' && el.clientWidth) out.push(el.tagName + '.' + el.className);
    }
    return out;
  })()`), []);
  try {
    await browser.send('Page.addScriptToEvaluateOnNewDocument', { source: ID_FAKE });
    await browser.navigate(`http://127.0.0.1:${server.address().port}/`);
    await waitFor('section', "!document.getElementById('noise-id').hidden");
    await ev(`state.servers = [
      { url: 'https://chat.example.org/client/', name: 'After Hours' },
      { url: 'http://192.168.1.20:8443/client/', name: '' },
      { url: 'https://studio.example/client/', name: 'Studio' },
    ]`);

    // Healthy records and an older app without records: nothing to say.
    await set(ok);
    await waitFor('rows', "document.querySelectorAll('.server-row').length === 3");
    assert.deepEqual(await notices(), []);

    // Same server saved twice: the holder keeps the link; Remove opens the
    // usual confirmation for that address only.
    await set({ ...ok, conflicts: [{ holder: 'https://chat.example.org', origins: ['http://192.168.1.20:8443', 'https://chat.example.org'] }] });
    await waitFor('conflict', "document.querySelector('#id-notices').textContent.includes('same server')");
    assert.equal(await ev("document.getElementById('noise-id').open"), true);
    assert.deepEqual(await notices(), [{
      title: '192.168.1.20:8443 and After Hours are the same server',
      detail: 'On this PC your Noise ID link stays with After Hours, so 192.168.1.20:8443 opens without it. To use your ID there instead, remove After Hours.',
      actions: ['Remove After Hours'],
    }]);
    await browser.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 760, deviceScaleFactor: 1, mobile: true });
    await fits();
    await browser.send('Emulation.clearDeviceMetricsOverride', {});
    // A refresh keeps the notice and its focused button: no focus loss and
    // no second announcement.
    await ev(`window.kept = document.querySelector('#id-notices button'); kept.focus();
      window.before = calls.length; state.version = '2.0.0-refreshed'; dispatchEvent(new CustomEvent('noise-desktop-servers'))`);
    await waitFor('refreshed', "calls.length > before && document.getElementById('version').textContent === 'Noise 2.0.0-refreshed'");
    assert.equal(await ev("document.activeElement === kept && kept.isConnected && document.querySelectorAll('#id-notices .notice').length === 1"), true);
    await ev("document.querySelector('#id-notices button').click()");
    await waitFor('remove dialog', "document.querySelector('.remove-dialog').open");
    assert.equal(await ev("document.getElementById('remove-title').textContent"), 'Remove After Hours?');
    assert.equal(await ev("document.activeElement.id"), 'remove-cancel');
    await ev("document.getElementById('remove-cancel').click()");
    await waitFor('kept', "!document.querySelector('.remove-dialog').open");
    assert.equal(await ev("document.activeElement === kept"), true, 'Cancel returns focus to Remove');

    // The holder is no longer in this list: no advice to remove it, only
    // buttons for addresses that are saved here.
    await ev(`state.servers = state.servers.filter(s => !s.url.startsWith('https://chat.'))`);
    await set({ ...ok, conflicts: [{ holder: 'https://chat.example.org', origins: ['http://192.168.1.20:8443', 'https://chat.example.org'] }] });
    await waitFor('holder gone', "document.querySelector('#id-notices').textContent.includes('Only one of these')");
    assert.deepEqual(await notices(), [{
      title: '192.168.1.20:8443 and chat.example.org are the same server',
      detail: 'Only one of these addresses can hold your Noise ID link on this PC. Remove the address you don’t use for Noise ID.',
      actions: ['Remove 192.168.1.20:8443'],
    }]);
    await ev(`state.servers.unshift({ url: 'https://chat.example.org/client/', name: 'After Hours' })`);

    // No holder yet (or links unreadable): either address can be removed.
    await set({ ...ok, serverLinks: 'damaged', conflicts: [{ holder: null, origins: ['http://192.168.1.20:8443', 'https://chat.example.org'] }] });
    await waitFor('damaged links', "document.querySelector('#id-notices').textContent.includes('signing paused')");
    const damaged = await notices();
    assert.equal(damaged.length, 2);
    assert.equal(damaged[0].title, 'Noise ID signing paused');
    assert.match(damaged[0].detail, /will not link servers or sign home conversations\. Remove the extra address for each server listed below, and Noise rebuilds the links/);
    assert.deepEqual(damaged[0].actions, []);
    assert.match(damaged[1].detail, /^Only one of these addresses can hold your Noise ID link on this PC\./);
    assert.deepEqual(damaged[1].actions, ['Remove 192.168.1.20:8443', 'Remove After Hours']);

    // Damaged without a conflict: fix other problems, else restore the file
    // from a profile backup. Never a reset.
    await set({ ...ok, serverLinks: 'damaged' });
    await waitFor('damaged alone', "document.querySelectorAll('#id-notices .notice').length === 1");
    assert.match((await notices())[0].detail, /restore pin_owners\.bin in %LOCALAPPDATA%\\Noise\\identity from a backup of this Windows profile\. Your ID and sign-ins are not affected\.$/);

    // History with no safe copy; both records blocked by Windows.
    await set({ ...ok, routeHistory: 'damaged' });
    await waitFor('history', "document.querySelector('#id-notices').textContent.includes('Home conversations paused')");
    assert.match((await notices())[0].detail, /it could repeat an earlier one\. Restore route_epochs\.bin .* Noise has not changed the file\. Links and sign-ins still work\.$/);
    await set({ ...ok, serverLinks: 'inaccessible', routeHistory: 'inaccessible' });
    await waitFor('blocked', "document.querySelector('#id-notices').textContent.includes('did not let')");
    assert.deepEqual(await notices(), [{
      title: 'Windows blocked Noise ID records',
      detail: 'Windows did not let Noise open your Noise ID server links and home conversation history. Close any other copy of Noise, check that security software allows %LOCALAPPDATA%\\Noise\\identity, then restart Noise. Nothing was changed.',
      actions: [],
    }]);

    // A repair is reported once by the app; the launcher keeps it until
    // dismissed.
    await set({ ...ok, recovered: ['routeHistory', 'serverLinksRebuilt', 'unknown'] });
    await waitFor('repaired', "document.querySelector('#id-notices').textContent.includes('repaired')");
    await set(ok);
    await waitFor('still shown', "document.querySelector('#id-notices').textContent.includes('repaired')");
    assert.deepEqual(await notices(), [{
      title: 'Noise ID records repaired',
      detail: 'Noise restored your Noise ID home conversation history from a protected copy. Noise rebuilt your Noise ID links from your saved servers. The damaged file was kept in %LOCALAPPDATA%\\Noise\\identity.',
      actions: ['Dismiss'],
    }]);
    await ev("document.querySelector('#id-notices button').focus(); document.querySelector('#id-notices button').click()");
    await waitFor('dismissed', "!document.querySelector('#id-notices .notice')");
    assert.equal(await ev("document.activeElement.id"), 'server-input', 'Dismiss leaves focus on the address field');

    // Each notice has its own title, even when several records need help.
    await set({ ...ok, serverLinks: 'damaged', routeHistory: 'inaccessible' });
    await waitFor('two problems', "document.querySelectorAll('#id-notices .notice').length === 2");
    assert.deepEqual((await notices()).map((n) => n.title), ['Windows blocked Noise ID records', 'Noise ID signing paused']);

    // No call to the app beyond reading state and the existing removal.
    assert.deepEqual(await ev("[...new Set(calls.map(c => c[0]))].sort()"), ['getState']);
    assert.deepEqual(browser.pageErrors, []);
  } finally {
    await browser.close();
    server.close();
  }
});
