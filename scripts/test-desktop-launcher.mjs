// The Windows app's launcher (src/desktop/launcher.html) with the app's
// bridge replaced by a fake, in a headless browser (P8-M): servers open in
// the app stay online while the launcher is shown, so their rows say so,
// Back (and Escape) returns to the one shown last, a status change from the
// app redraws the list, and adding a server still goes to `openServer`.
// Run: node --test --test-isolation=none scripts/test-desktop-launcher.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import { launchBrowser } from './browser/cdp.mjs';

const LAUNCHER = fs.readFileSync(new URL('../src/desktop/launcher.html', import.meta.url), 'utf8');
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
  const server = http.createServer((req, res) => {
    res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
    res.end(LAUNCHER);
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const browser = await launchBrowser({ label: 'launcher' });
  const waitFor = async (what, expression) => {
    for (let i = 0; i < 100; i++) {
      if (await browser.evaluate(expression).catch(() => false)) return;
      await new Promise((r) => setTimeout(r, 30));
    }
    assert.fail(`${what}: ${expression} / ${browser.pageErrors.slice(-2).join(', ')}`);
  };
  const rows = "[...document.querySelectorAll('.server-row .server-url')].map((e) => e.textContent)";
  try {
    await browser.send('Page.addScriptToEvaluateOnNewDocument', { source: FAKE });
    await browser.navigate(`http://127.0.0.1:${server.address().port}/`);
    await waitFor('rows', "document.querySelectorAll('.server-row').length === 3");
    assert.deepEqual(await browser.evaluate(rows), [
      'https://alpha.example/client/ · In voice',
      'https://bravo.example/client/ · Online',
      'https://charlie.example/client/',
    ]);
    // Back goes to the server shown last (the last open one).
    assert.equal(await browser.evaluate("document.getElementById('back').hidden"), false);
    assert.equal(await browser.evaluate("document.getElementById('back').textContent"), '← Back to Bravo');
    await browser.evaluate("document.getElementById('back').click()");
    await waitFor('back', "calls.some((c) => c[0] === 'openServer' && c[1] === 'https://bravo.example/client/')");
    // Escape does the same.
    await browser.evaluate("calls.length = 0; document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))");
    await waitFor('escape', "calls.some((c) => c[0] === 'openServer' && c[1] === 'https://bravo.example/client/')");
    // The app's status event redraws: voice moved to Bravo, Alpha closed.
    await browser.evaluate(`state.openServers = [{ url: 'https://bravo.example/client/', shown: false, voice: true, dms: 0, mentions: 0 }];
      window.dispatchEvent(new CustomEvent('noise-desktop-servers', { detail: { openServers: state.openServers } }))`);
    await waitFor('redrawn', `${rows}[1] === 'https://bravo.example/client/ · In voice'`);
    assert.deepEqual(await browser.evaluate(rows), [
      'https://alpha.example/client/',
      'https://bravo.example/client/ · In voice',
      'https://charlie.example/client/',
    ]);
    // Removing a server also clears its sign-in. Escape must not switch
    // servers and the initially focused action must be safe on Enter.
    await browser.evaluate("calls.length = 0; document.querySelectorAll('.btn-danger')[1].click()");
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
    await browser.evaluate("document.querySelectorAll('.btn-danger')[1].click()");
    await press('Enter', 13);
    await waitFor('cancelled on Enter', "!document.querySelector('dialog[open]')");
    assert.equal(await browser.evaluate("calls.some(c=>c[0]==='removeServer')"), false);
    await browser.evaluate(`window.__noiseDesktop.removeServer = async url => {
      calls.push(['removeServer',url]); throw Error('Cannot save ' + 'x'.repeat(250));
    }; document.querySelectorAll('.btn-danger')[1].click(); document.querySelector('#remove-confirm').click()`);
    await waitFor('failed removal', "document.querySelector('#error').textContent.includes('Cannot save')");
    assert.deepEqual(await browser.evaluate("calls.filter(c=>c[0]==='removeServer')"), [['removeServer','https://bravo.example/client/']]);
    assert.equal(await browser.evaluate("getComputedStyle(document.querySelector('#error')).userSelect"), 'text');
    assert.equal(await browser.evaluate("document.querySelector('#error').scrollWidth <= document.querySelector('#error').clientWidth"), true);
    await browser.evaluate(`window.__noiseDesktop.removeServer = async url => {
      state.servers = state.servers.filter(s=>s.url!==url);
    }; document.querySelectorAll('.btn-danger')[2].click(); document.querySelector('#remove-confirm').click()`);
    await waitFor('removed and ready for an invite', "document.querySelectorAll('.server-row').length===2 && document.activeElement.id === 'server-input'");
    // Adding a server still goes to the app; with none open there is no Back.
    await browser.evaluate(`calls.length = 0; state.openServers = [];
      window.dispatchEvent(new CustomEvent('noise-desktop-servers', { detail: { openServers: [] } }))`);
    await waitFor('no back', "document.getElementById('back').hidden === true");
    await browser.evaluate(`state.loadProblems = [{name:'Alpha', url:state.servers[0].url, message:'HTTP 502', retryIn:5, automatic:true}];
      state.settingsProblem = {detail:'Cannot read settings', savingPaused:true};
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
    assert.deepEqual(browser.pageErrors, []);
  } finally {
    await browser.close();
    server.close();
  }
});
