// The Windows app's bundled source picker (src/desktop/picker/, WP8): run
// the real picker document in a cross-origin frame of a test page in a
// headless browser, with the app's frame channel (chrome.webview) replaced
// by a relay to the test page. Checks the catalogue UI (tabs with counts,
// tiles, keyboard), the messages to the app, the theme guard, that
// only the user's own input in the frame confirms a source (a script-made
// click or key press does not), and that a hidden or covered frame reports
// itself not visible (IntersectionObserver v2), which the app requires
// before a confirmation.
// Run: node --test --test-isolation=none scripts/test-desktop-picker.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import { launchBrowser } from './browser/cdp.mjs';

const dir = new URL('../src/desktop/picker/', import.meta.url);
const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' };
const HOST = `<!doctype html><body style="margin:0"><iframe id="f" style="border:0;width:736px;height:268px"></iframe>
<div id="cover" style="position:fixed;left:0;top:0;width:736px;height:268px;background:#000;display:none"></div>
<script>
window.posted = [];
addEventListener('message', (e) => { if (e.data && e.data.fromPicker) posted.push(e.data.fromPicker); });
window.send = (m) => document.getElementById('f').contentWindow.postMessage({ toPicker: m }, '*');
</script></body>`;
// The stand-in for WebView2's frame channel, in the picker frame only.
const STUB = `if (location.pathname.endsWith('/picker.html')) {
  const listeners = [];
  window.chrome = { webview: {
    postMessage: (m) => parent.postMessage({ fromPicker: JSON.parse(JSON.stringify(m)) }, '*'),
    addEventListener: (type, fn) => { if (type === 'message') listeners.push(fn); },
  } };
  addEventListener('message', (e) => { if (e.data && e.data.toPicker) listeners.forEach((fn) => fn({ data: e.data.toPicker })); });
}`;
const JPEG = '/9j/4AAQSkZJRgABAQ==';
const sources = [
  { id: '1', kind: 'game', title: 'Starfield', width: 3840, height: 2160, fps: 120, jpeg: JPEG },
  { id: '2', kind: 'window', title: 'Visual Studio Code', width: 2560, height: 1440, fps: null, jpeg: null },
  { id: '3', kind: 'window', title: 'Spotify', width: 1280, height: 800, fps: null, jpeg: null },
  { id: '4', kind: 'screen', title: 'Display 1', width: 3840, height: 2160, fps: 60, jpeg: JPEG },
];

test('bundled picker frame', { timeout: 60000 }, async (t) => {
  const server = http.createServer((req, res) => {
    const path = new URL(req.url, 'http://x').pathname;
    if (path === '/host.html') { res.writeHead(200, { 'Content-Type': 'text/html' }); return res.end(HOST); }
    const file = path.slice(1);
    if (!/^[a-z]+\.(html|js|css)$/.test(file) || !fs.existsSync(new URL(file, dir))) { res.writeHead(404); return res.end(); }
    res.writeHead(200, { 'Content-Type': types[file.slice(file.lastIndexOf('.'))] });
    res.end(fs.readFileSync(new URL(file, dir)));
  });
  // The same files on a second port: another origin of the same site, so
  // the frame shares the page's process and the stub reaches it.
  const frameServer = http.createServer(server.listeners('request')[0]);
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  await new Promise((r) => frameServer.listen(0, '127.0.0.1', r));
  const port = server.address().port, framePort = frameServer.address().port;
  const browser = await launchBrowser({ label: 'picker' });
  try {
    await browser.send('Page.enable');
    // A desktop-sized viewport: the sheet's frame is 760 px wide at most.
    await browser.send('Emulation.setDeviceMetricsOverride', { width: 900, height: 600, deviceScaleFactor: 1, mobile: false });
    await browser.send('Page.addScriptToEvaluateOnNewDocument', { source: STUB });
    // Cross-origin, as in the app: the picker on another port.
    await browser.navigate(`http://127.0.0.1:${port}/host.html`);
    const posted = () => browser.evaluate('posted.splice(0)');
    // Every message the frame posted, in order; each wait consumes up to
    // and including its match.
    const queue = [];
    const until = async (fn, what) => {
      for (let i = 0; i < 100; i++) {
        queue.push(...await posted());
        const at = queue.findIndex(fn);
        if (at >= 0) return queue.splice(0, at + 1).pop();
        await new Promise((r) => setTimeout(r, 50));
      }
      assert.fail(`no ${what} in ${JSON.stringify(queue)}`);
    };
    const theme = new URLSearchParams({ fg: '#18181b', fg3: '#5c5c66', bg1: '#ededf0', bg2: '#f6f6f7', bg4:'#dfdfe0', amber: '#8a4b00', 'amber-ink':'#ffffff', 'amber-soft': 'rgba(255, 181, 98, 0.22)' });
    await browser.evaluate(`document.getElementById('f').src = 'http://127.0.0.1:${framePort}/picker.html#${theme}'`);
    await until((m) => m.op === 'hello', 'hello');
    await browser.evaluate(`send({op:'bound',purpose:'video'})`);
    await until((m) => m.op === 'list', 'list after bound');
    await browser.evaluate(`send(${JSON.stringify({ op: 'sources', sources })})`);

    await t.test('the first source is selected and the frame reports itself visible', async () => {
      await until((m) => m.op === 'state' && m.selected === '1' && m.visible === true, 'visible state');
    });

    // Inspect the frame's DOM from an isolated world (the page itself cannot
    // reach into a cross-origin frame).
    const frameEval = async (expression) => {
      const { frameTree } = await browser.send('Page.getFrameTree');
      const child = (frameTree.childFrames || []).find((f) => f.frame.url.includes('/picker.html'));
      assert.ok(child, 'picker frame');
      const { executionContextId } = await browser.send('Page.createIsolatedWorld', { frameId: child.frame.id, worldName: 'test' });
      const r = await browser.send('Runtime.evaluate', { expression, contextId: executionContextId, returnByValue: true, userGesture: true });
      if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
      return r.result.value;
    };
    await t.test('tabs with counts, tiles with title, class, size and fps', async () => {
      const text = await frameEval(`[...document.querySelectorAll('.source-tabs button')].map(b => b.textContent)`);
      // A fullscreen window (the game) is listed under Windows too (rc.3 F-09).
      assert.deepEqual(text, ['All4', 'Games1', 'Windows3', 'Screens1', 'Use the Windows picker'], JSON.stringify(text));
      const tiles = await frameEval(`[...document.querySelectorAll('.capture-source')].map(b => [b.dataset.id, b.textContent, b.getAttribute('aria-pressed'), !!b.querySelector('img').src])`);
      assert.deepEqual(tiles[0], ['1', 'Starfield3840×2160 · 120 fps', 'true', true]);
      assert.deepEqual(tiles[1], ['2', 'Visual Studio Code2560×1440', 'false', false]);
      assert.equal(await frameEval(`document.querySelector('.source-actions span').textContent`), '');
      assert.equal(await frameEval(`document.querySelector('input[type=search]') === null`), true);
      // The host's light theme passed the readability check.
      assert.equal(await frameEval(`getComputedStyle(document.documentElement).getPropertyValue('--fg').trim()`), '#18181b');
    });

    await t.test('keyboard, tabs and actions reach the app only', async () => {
      await frameEval(`document.querySelector('.capture-source').focus(); document.querySelector('.capture-source').dispatchEvent(new KeyboardEvent('keydown', {key:'ArrowRight', bubbles:true}))`);
      await until((m) => m.op === 'state' && m.selected === '2', 'arrow selection');
      await frameEval(`document.querySelector('.source-tabs button:nth-child(4)').click()`);
      await until((m) => m.op === 'state' && m.selected === '4', 'screen tab selection');
      await frameEval(`document.body.dispatchEvent(new KeyboardEvent('keydown', {key:'Escape', bubbles:true}))`);
      await until((m) => m.op === 'cancel', 'cancel');
      await frameEval(`document.querySelector('.system-picker').click()`);
      await until((m) => m.op === 'system', 'system picker');
    });

    // Real input, as the user's mouse and keyboard deliver it.
    // Real input to a cross-origin frame that just changed can be dropped
    // by Chromium (seen here as flaky clicks): let it settle first.
    const click = async ([x, y], clickCount = 1) => {
      await new Promise((r) => setTimeout(r, 700));
      await browser.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
      for (let n = 1; n <= clickCount; n++) {
        for (const type of ['mousePressed', 'mouseReleased']) {
          await browser.send('Input.dispatchMouseEvent', { type, x, y, button: 'left', clickCount: n });
        }
      }
    };
    const centre = (selector) => frameEval(`(() => { const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    const quiet = async (ms) => { await new Promise((r) => setTimeout(r, ms)); queue.push(...await posted()); return queue.splice(0); };

    await t.test('both paging directions work without confirming a source on Enter', async () => {
      await frameEval("document.querySelector('.source-tabs button').click()");
      assert.equal(await frameEval("document.querySelector('.capture-source[aria-pressed=true]').getBoundingClientRect().right <= innerWidth"), true);
      await frameEval("document.querySelector('.capture-source').click()");
      const page = async (selector) => {
        // Selecting the first card scrolls back from the previously selected
        // screen. The scroll event reveals Next on the following frame.
        const ready = Date.now() + 4000;
        while (Date.now() < ready && await frameEval(`document.querySelector('${selector}').hidden`)) {
          await new Promise(resolve => setTimeout(resolve, 40));
        }
        assert.equal(await frameEval(`document.querySelector('${selector}').focus(); document.activeElement.matches('${selector}')`), true, selector + ' ready for Enter');
        for (const type of ['keyDown', 'keyUp']) await browser.send('Input.dispatchKeyEvent', { type, key:'Enter', code:'Enter', text:type === 'keyDown' ? '\r' : '', windowsVirtualKeyCode:13 });
        // The source strip scrolls smoothly. Wait for the end stop even on
        // a slow compositor, then check every message from the key press.
        const end = Date.now() + 4000;
        while (Date.now() < end && !await frameEval(`document.querySelector('${selector}').hidden`)) {
          await new Promise(resolve => setTimeout(resolve, 40));
        }
        assert.deepEqual((await quiet(100)).filter(m => m.op === 'confirm'), []);
      };
      await page('.sources-next');
      assert.equal(await frameEval("document.querySelector('.sources-next').hidden"), true);
      await page('.sources-prev');
      assert.equal(await frameEval("document.querySelector('.source-list').scrollLeft"), 0);
      assert.equal(await frameEval("document.querySelector('.sources-prev').hidden"), true);
      await frameEval("document.querySelector('.source-tabs button:nth-child(4)').click()");
    });

    await t.test('W239: one trusted click or Enter confirms in video mode; confirm=1 asks first for wide sound', async () => {
      // One-choice mode hides the redundant Go live button; Enter on a focused card confirms at once.
      assert.equal(await frameEval(`document.querySelector('.confirm').hidden`), true);
      await frameEval("document.querySelector('.source-tabs button').click(); document.querySelectorAll('.capture-source')[1].focus()");
      for (const type of ['keyDown', 'keyUp']) await browser.send('Input.dispatchKeyEvent', {
        type, key:'Enter', code:'Enter', text:type === 'keyDown' ? '\r' : '', windowsVirtualKeyCode:13,
      });
      assert.deepEqual(await until((m) => m.op === 'confirm', 'one-press Enter confirm'), { op: 'confirm', selected: '2', purpose: 'video' });
      assert.equal(await frameEval("document.querySelector('.capture-source[aria-pressed=true]').dataset.id"), '2');
      // With confirm=1 (All PC audio), Enter on a different card selects it first before confirming.
      const wideUrl = `http://127.0.0.1:${framePort}/picker.html#${theme}&confirm=1`;
      await browser.evaluate(`document.getElementById('f').src = '${wideUrl}'`);
      await quiet(150);
      assert.equal(await frameEval(`document.querySelector('.confirm').hidden`), false);
      await frameEval("document.querySelectorAll('.capture-source')[0].focus()");
      for (const type of ['keyDown', 'keyUp']) await browser.send('Input.dispatchKeyEvent', {
        type, key:'Enter', code:'Enter', text:type === 'keyDown' ? '\r' : '', windowsVirtualKeyCode:13,
      });
      assert.deepEqual((await quiet(100)).filter(m => m.op === 'confirm'), []);
      assert.equal(await frameEval("document.querySelector('.capture-source[aria-pressed=true]').dataset.id"), '1');
      await browser.evaluate(`document.getElementById('f').src = 'http://127.0.0.1:${framePort}/picker.html#${theme}'`);
      await quiet(150);
    });

    await t.test('touch actions fit the frame and forced colours distinguish selection', async () => {
      await browser.send('Emulation.setTouchEmulationEnabled', { enabled:true });
      await browser.send('Emulation.setEmulatedMedia', { features:[{ name:'forced-colors', value:'active' }] });
      await frameEval("document.querySelector('.source-tabs button').click()");
      for (const width of [736, 620, 480, 320]) {
        await browser.evaluate(`document.querySelector('#f').style.width='${width}px'`);
        await quiet(100);
        const issues = await frameEval(`[...document.querySelectorAll('button:not([hidden])')].filter(b => {
          const r = b.getBoundingClientRect();
          return r.width < 44 || r.height < 44 || r.bottom > innerHeight || r.top < 0 ||
            (!b.matches('.capture-source') && (r.left < 0 || r.right > innerWidth));
        }).map(b=>b.textContent)`);
        assert.deepEqual(issues, [], 'at ' + width);
        for (const group of ['.source-tabs', '.source-list']) {
          assert.equal(await frameEval(`['true','false'].map(v => getComputedStyle(document.querySelector('${group} [aria-pressed='+v+']')).borderBottomColor).every((c,i,a)=>!i||c!==a[0])`), true);
        }
      }
      await browser.evaluate("document.querySelector('#f').style.width='736px'");
      await browser.send('Emulation.setTouchEmulationEnabled', { enabled:false });
      await browser.send('Emulation.setEmulatedMedia', { features:[] });
      await frameEval("document.querySelector('.source-tabs button:nth-child(4)').click()");
    });

    await t.test('only the user’s own click, double click or Enter in the frame confirms', async () => {
      assert.equal(await frameEval(`document.querySelector('.confirm').textContent`), 'Go live');
      // A script cannot confirm for the user, even with the frame's activation.
      await frameEval(`document.querySelector('.capture-source').click()`);
      await frameEval(`document.querySelector('.confirm').click()`);
      await frameEval(`document.body.dispatchEvent(new KeyboardEvent('keydown', {key:'Enter', bubbles:true}))`);
      await frameEval(`document.querySelector('.capture-source').dispatchEvent(new MouseEvent('dblclick', {bubbles:true}))`);
      assert.deepEqual((await quiet(300)).filter((m) => m.op === 'confirm'), []);
      // W239: one trusted click on a source tile confirms immediately in video mode.
      await click(await centre('.capture-source[data-id="4"]'));
      assert.deepEqual(await until((m) => m.op === 'confirm', 'one-click tile confirm'), { op: 'confirm', selected: '4', purpose: 'video' });
      // With confirm=1 (wide sound), clicking a tile only selects it; Go live, Enter or dblclick confirms.
      await browser.evaluate(`document.getElementById('f').src = 'http://127.0.0.1:${framePort}/picker.html#${theme}&confirm=1'`);
      await quiet(150);
      await frameEval(`document.querySelector('.source-tabs button').click()`);
      await click(await centre('.capture-source[data-id="2"]'));
      await until((m) => m.op === 'state' && m.selected === '2', 'clicked tile in confirm mode');
      assert.deepEqual((await quiet(150)).filter((m) => m.op === 'confirm'), []);
      for (const type of ['keyDown', 'keyUp']) await browser.send('Input.dispatchKeyEvent', { type, key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
      assert.deepEqual(await until((m) => m.op === 'confirm', 'Enter confirm'), { op: 'confirm', selected: '2', purpose: 'video' });
      await click(await centre('.confirm'));
      assert.deepEqual(await until((m) => m.op === 'confirm', 'clicked confirm'), { op: 'confirm', selected: '2', purpose: 'video' });
      await click(await centre('.capture-source[data-id="2"]'), 2);
      assert.deepEqual(await until((m) => m.op === 'confirm', 'double click confirm'), { op: 'confirm', selected: '2', purpose: 'video' });
      await browser.evaluate(`document.getElementById('f').src = 'http://127.0.0.1:${framePort}/picker.html#${theme}'`);
      await quiet(150);
      // The app refused it (not shown long enough): the frame says why.
      await browser.evaluate(`send({op:'unconfirmed'})`);
      await new Promise((r) => setTimeout(r, 100));
      assert.equal(await frameEval(`document.querySelector('.source-actions span').textContent`), 'Show the whole list to go live');
    });

    await t.test('a covered or translucent frame is not visible', async () => {
      await browser.evaluate(`document.getElementById('cover').style.display = 'block'`);
      await until((m) => m.op === 'state' && m.visible === false, 'covered');
      await browser.evaluate(`document.getElementById('cover').style.display = 'none'`);
      await until((m) => m.op === 'state' && m.visible === true, 'uncovered');
      await browser.evaluate(`document.getElementById('f').style.opacity = '0.5'`);
      await until((m) => m.op === 'state' && m.visible === false, 'translucent');
      await browser.evaluate(`document.getElementById('f').style.opacity = '1'`);
      await until((m) => m.op === 'state' && m.visible === true, 'opaque again');
      // Too small to read, even if unobscured.
      await browser.evaluate(`document.getElementById('f').style.height = '120px'`);
      await until((m) => m.op === 'state' && m.visible === false, 'shrunk');
    });

    await t.test('transparent text with high uncomposited contrast falls back', async () => {
      for (const fg of ['#18181b00','rgba(24,24,27,0.10)']) {
        const translucent = new URLSearchParams(theme); translucent.set('fg',fg);
        await browser.evaluate("document.getElementById('f').src = 'about:blank'");
        await browser.evaluate(`document.getElementById('f').src = 'http://127.0.0.1:${framePort}/picker.html#${translucent}'`);
        await until(m => m.op === 'hello','transparent theme loaded');
        assert.equal(await frameEval("getComputedStyle(document.documentElement).getPropertyValue('--fg').trim()"), '#ececef');
      }
    });
    await t.test('an unreadable host theme is ignored; Apply for a live change', async () => {
      const bad = new URLSearchParams({ fg: '#111111', fg3: '#111111', bg1: '#101010', bg2: '#101010', amber: '#121212', action: 'apply' });
      await browser.evaluate(`document.getElementById('f').src = 'about:blank'`);
      await browser.evaluate(`document.getElementById('f').src = 'http://127.0.0.1:${framePort}/picker.html#${bad}'`);
      await until((m) => m.op === 'hello', 'hello after reload');
      assert.equal(await frameEval(`getComputedStyle(document.documentElement).getPropertyValue('--fg').trim()`), '#ececef');
      assert.equal(await frameEval(`document.querySelector('.confirm').textContent`), 'Apply');
    });

    await t.test('an audio app: only a trusted press of the frame’s own Apply authorizes; never replaced; focus kept', async () => {
      const url = (armed) => `http://127.0.0.1:${framePort}/picker.html#${new URLSearchParams({ action: 'apply', purpose: 'audio', armed })}`;
      await browser.evaluate(`document.getElementById('f').src = 'about:blank'`);
      await browser.evaluate(`document.getElementById('f').src = '${url(1)}'`);
      queue.length = 0;
      await until((m) => m.op === 'hello', 'audio hello');
      await browser.evaluate(`send({op:'bound',purpose:'audio'})`);
      await until((m) => m.op === 'list', 'audio list');
      const apps = sources.filter((s) => s.kind !== 'screen');
      await browser.evaluate(`send(${JSON.stringify({ op: 'sources', sources: apps })})`);
      const shown = () => frameEval(`({tabs:[...document.querySelectorAll('.source-tabs button')].map(b => b.textContent),
        pressed:[...document.querySelectorAll('.capture-source')].filter(b => b.getAttribute('aria-pressed') === 'true').map(b => b.dataset.id),
        cards:[...document.querySelectorAll('.capture-source')].map(b => b.dataset.id),
        actions:[...document.querySelectorAll('.source-actions button')].map(b => [b.textContent, getComputedStyle(b).visibility, Math.round(b.getBoundingClientRect().left)]),
        bottom:Math.round(document.querySelector('.confirm').getBoundingClientRect().bottom), height:innerHeight,
        apply:!document.querySelector('.confirm').disabled, focus:document.activeElement?.dataset?.id || document.activeElement?.textContent || ''})`);
      for (let i = 0; i < 50 && (await shown()).cards.length < 3; i++) await new Promise((r) => setTimeout(r, 50));
      const first = await shown();
      assert.deepEqual(first.tabs, ['All3', 'Games1', 'Windows3'], 'no Screens and no Windows picker');
      assert.deepEqual(first.pressed, [], 'nothing selected on first display');
      assert.deepEqual(first.actions.map(([t, v]) => [t, v]), [['Cancel', 'visible'], ['Apply', 'visible']], 'Cancel then Apply');
      assert.ok(first.actions[0][2] < first.actions[1][2] && first.height - first.bottom <= 12, 'on the bottom edge');
      assert.equal(first.apply, false, 'Apply unavailable until an app is chosen');
      // The person picks Spotify with a real click, then double-clicks it and
      // presses Enter on it: a selection, never an authorization.
      await click(await centre('.capture-source[data-id="3"]'));
      await until((m) => m.op === 'state' && m.selected === '3', 'chosen app');
      assert.equal((await shown()).apply, true);
      await click(await centre('.capture-source[data-id="3"]'), 2);
      for (const type of ['keyDown', 'keyUp']) await browser.send('Input.dispatchKeyEvent', { type, key:'Enter', code:'Enter', text:type === 'keyDown' ? '\r' : '', windowsVirtualKeyCode:13 });
      await frameEval(`document.querySelector('.capture-source[data-id="3"]').dispatchEvent(new KeyboardEvent('keydown', {key:'ArrowLeft', bubbles:true}))`);
      await until((m) => m.op === 'state' && m.selected === '2', 'arrow selection');
      await click(await centre('.capture-source[data-id="3"]'));
      await until((m) => m.op === 'state' && m.selected === '3', 'back to Spotify');
      // A script press of Apply, and an app refusal: still nothing, no retry.
      await frameEval(`document.querySelector('.confirm').click()`);
      await browser.evaluate(`send({op:'unconfirmed'})`);
      assert.deepEqual((await quiet(900)).filter((m) => m.op === 'confirm'), [], 'no confirm without a real Apply');
      // Disarmed by the sheet (another Audio choice): the pair keeps its place, unusable.
      const at = await centre('.confirm');
      await browser.evaluate(`document.getElementById('f').src = '${url(0)}'`);
      await new Promise((r) => setTimeout(r, 200));
      const disarmed = await shown();
      assert.deepEqual(disarmed.actions.map(([t, v, x]) => [t, v, x]), first.actions.map(([t, , x]) => [t, 'hidden', x]));
      assert.deepEqual(disarmed.pressed, ['3'], 'the same document keeps the choice');
      await click(at);
      assert.deepEqual((await quiet(300)).filter((m) => m.op === 'confirm'), []);
      // Armed again, a real press of Apply authorizes exactly the chosen app.
      await browser.evaluate(`document.getElementById('f').src = '${url(1)}'`);
      await new Promise((r) => setTimeout(r, 200));
      await click(await centre('.confirm'));
      assert.deepEqual(await until((m) => m.op === 'confirm', 'Apply'), { op: 'confirm', selected: '3', purpose: 'audio' });
      await click(await centre('.cancel'));
      await until((m) => m.op === 'cancel', 'frame Cancel');
      // Spotify quits: no replacement, Apply unavailable, focus on a neighbour.
      await frameEval(`document.querySelector('.capture-source[data-id="3"]').focus()`);
      await browser.evaluate(`send(${JSON.stringify({ op: 'sources', sources: apps.filter((s) => s.id !== '3') })})`);
      await until((m) => m.op === 'state' && m.selected === null, 'cleared selection');
      const gone = await shown();
      assert.deepEqual(gone.pressed, []);
      assert.equal(gone.apply, false);
      assert.equal(gone.focus, '2', 'focus moves to the neighbouring card without selecting it');
      await click(await centre('.confirm'));
      assert.ok((await quiet(300)).every((m) => (m.op !== 'state' || m.selected === null) && m.op !== 'confirm'), 'no confirm for a vanished app');
    });

    await t.test('trusted bound.purpose overrides untrusted or stale URL fragments in both directions', async () => {
      // Attack: host omits `purpose=audio` (and `armed=1`) from the fragment on an audio-bound picker.
      const spoofedAudio = `http://127.0.0.1:${framePort}/picker.html#action=apply`;
      await browser.evaluate(`document.getElementById('f').src = 'about:blank'`);
      await browser.evaluate(`document.getElementById('f').src = '${spoofedAudio}'`);
      queue.length = 0;
      await until((m) => m.op === 'hello', 'spoofed audio hello');
      await browser.evaluate(`send({op:'bound',purpose:'audio'})`);
      await until((m) => m.op === 'list', 'spoofed audio list');
      const apps = sources.filter((s) => s.kind !== 'screen');
      await browser.evaluate(`send(${JSON.stringify({ op: 'sources', sources: apps })})`);
      const state = () => frameEval(`({
        tabs:[...document.querySelectorAll('.source-tabs button')].map(b => b.textContent),
        pressed:[...document.querySelectorAll('.capture-source[aria-pressed=true]')].map(b => b.dataset.id),
        actions:[...document.querySelectorAll('.source-actions button')].map(b => [b.textContent, getComputedStyle(b).visibility]),
        apply:!document.querySelector('.confirm').disabled,
        cards:document.querySelectorAll('.capture-source').length,
      })`);
      for (let i = 0; i < 50 && (await state()).cards < 3; i++) await new Promise((r) => setTimeout(r, 50));
      const disarmed = await state();
      assert.deepEqual(disarmed.tabs, ['All3', 'Games1', 'Windows3'], 'Screens and Windows picker removed by bound.purpose');
      assert.deepEqual(disarmed.pressed, [], 'no auto-selection despite missing #purpose=audio');
      assert.deepEqual(disarmed.actions, [['Cancel', 'hidden'], ['Apply', 'hidden']], 'disarmed when armed=1 absent');
      assert.equal(disarmed.apply, false);

      // Even after arming without `#purpose=audio`, audio guards still hold:
      // double-click and Enter on a card never confirm; only trusted Apply does.
      await browser.evaluate(`document.getElementById('f').src = '${spoofedAudio}&armed=1'`);
      await new Promise((r) => setTimeout(r, 200));
      await click(await centre('.capture-source[data-id="2"]'));
      await until((m) => m.op === 'state' && m.selected === '2', 'selected app under spoofed hash');
      await click(await centre('.capture-source[data-id="2"]'), 2);
      for (const type of ['keyDown', 'keyUp']) await browser.send('Input.dispatchKeyEvent', { type, key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
      assert.deepEqual((await quiet(300)).filter((m) => m.op === 'confirm'), [], 'card dblclick/Enter blocked');
      await click(await centre('.confirm'));
      assert.deepEqual(await until((m) => m.op === 'confirm', 'trusted Apply'), { op: 'confirm', selected: '2', purpose: 'audio' });

      // Stale `#purpose=audio&armed=0` fragment on a video-bound picker is overridden to video.
      const staleVideo = `http://127.0.0.1:${framePort}/picker.html#purpose=audio&armed=0`;
      await browser.evaluate(`document.getElementById('f').src = 'about:blank'`);
      await browser.evaluate(`document.getElementById('f').src = '${staleVideo}'`);
      queue.length = 0;
      await until((m) => m.op === 'hello', 'stale video hello');
      await browser.evaluate(`send({op:'bound',purpose:'video'})`);
      await until((m) => m.op === 'list', 'stale video list');
      await browser.evaluate(`send(${JSON.stringify({ op: 'sources', sources })})`);
      await until((m) => m.op === 'state' && m.selected === '1', 'video auto-selected despite stale audio hash');
      const vid = await state();
      assert.deepEqual(vid.tabs, ['All4', 'Games1', 'Windows3', 'Screens1', 'Use the Windows picker']);
      assert.equal(await frameEval(`document.querySelector('.confirm').hidden`), true);
      assert.equal(vid.apply, true);
      await click(await centre('.capture-source[data-id="1"]'));
      assert.deepEqual(await until((m) => m.op === 'confirm', 'video confirm'), { op: 'confirm', selected: '1', purpose: 'video' });
    });
  } finally {
    await browser.close();
    server.close();
    frameServer.close();
  }
});
