// Real Settings, theme, keybind and update modules with synthetic data.
// No Noise server, service worker, notification permission or installer.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import { launchBrowser } from './browser/cdp.mjs';

const root = new URL('../src/browser/', import.meta.url);
const fixture = fs.readFileSync(new URL('index.html', root), 'utf8')
  .replace('name="noise-build" content=""', 'name="noise-build" content="1234567890abcdef"')
  .replace('<script type="module" src="/client/app.mjs"></script>', `<script type="module">
    import { Settings } from './settings.mjs';
    import { updateWindows } from './pwa.mjs';
    window.q = selector => document.querySelector(selector);
    window.settings = new Settings({}, {rank:'member', member_id:1}, async()=>{}, {});
    settings.updateWindows = updateWindows;
    window.ready = true;
  </script>`);

test('phone preferences, Undo and Windows update choices', {timeout: 60000}, async () => {
  const server = http.createServer((request, response) => {
    const file = request.url.match(/^\/client\/([a-z0-9.-]+\.(?:mjs|js|css))$/)?.[1];
    if (request.url === '/client/' || request.url === '/client/?win') {
      response.writeHead(200, {'Content-Type':'text/html; charset=utf-8'});
      response.end(fixture);
    } else if (file && fs.existsSync(new URL(file, root))) {
      response.writeHead(200, {'Content-Type':file.endsWith('.css') ? 'text/css' : 'text/javascript'});
      response.end(fs.readFileSync(new URL(file, root)));
    } else { response.writeHead(404); response.end(); }
  });
  const browser = await launchBrowser({label:'settings-preferences'});
  const run = code => browser.evaluate(`(async () => { ${code} })()`);
  const wait = async expr => {
    for (let i=0; i<200; i++) {
      if (await browser.evaluate(expr).catch(() => false)) return;
      await new Promise(resolve => setTimeout(resolve, 30));
    }
    assert.fail(expr + ' / ' + browser.pageErrors.join(', '));
  };
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    const url = `http://127.0.0.1:${server.address().port}/client/`;
    await browser.send('Emulation.setDeviceMetricsOverride', {width:320,height:568,deviceScaleFactor:1.5,mobile:true});
    await browser.send('Emulation.setTouchEmulationEnabled', {enabled:true});
    await browser.send('Page.addScriptToEvaluateOnNewDocument', {source:`
      Object.defineProperty(navigator,'serviceWorker',{value:undefined});
      window.version = {build:'1234567890abcdef'};
      window.fetch = async () => ({ok:true,json:async()=>version});
      if (location.hash === '#windows') {
        window.__noiseDesktop = {
          getState:async()=>({version:'2.0.0',openServers:[]}),
          checkUpdates:async()=>window.offer || ({latest:'2.0.1',current:'2.0.0',source:'github',canInstall:true,updateAvailable:true}),
          prepareUpdate:async()=>{ window.prepared = (window.prepared || 0) + 1; return !!window.approve; },
          openExternal:async url=>{ window.externalUrl=url; },
          installUpdate:async version=>{window.installedVersion=version;return true}
        };
      }
      localStorage.setItem('noise.mockup.appearance.v1', JSON.stringify({
        theme:'custom-1', shortcutHints:true, custom:[{id:'custom-1',name:'Orchid',canvas:'#112233',accent:'#ffddee'}]
      }));
      localStorage.setItem('noise.keybinds.v1',JSON.stringify({ptt:'G'}));
    `});
    await browser.navigate(url);
    await wait('window.ready');
    assert.deepEqual(await run(`
      q('#settings-editor').showModal(); settings.page('install');
      q('#settings-search').value='keybind'; settings.search();
      const found=q('#settings-results [data-goto=keybinds]');
      settings.clearSearch();
      q('#settings-search').dispatchEvent(new KeyboardEvent('keydown',{key:'Unidentified',keyCode:229,bubbles:true}));
      return [document.body.dataset.layout, document.body.dataset.shortcutHints, !!found, q('[data-page=keybinds]').hidden,
        q('[data-page=desktop]').hidden, q('[data-row=desktop-notify]').hidden, q('#sl-shortcuts').hidden,
        q('#shortcut-hints').closest('.row').hidden, q('[data-settings=install]').checkVisibility()];`),
      ['phone','off',false,true,true,true,true,true,true]);
    assert.deepEqual(await run(`
      const ev = new Event('beforeinstallprompt',{cancelable:true});
      ev.prompt = async()=>{window.prompted=true}; ev.userChoice = Promise.resolve({ outcome:'accepted' });
      dispatchEvent(ev);
      const height=q('#install-phone').offsetHeight;
      q('#install-phone').click(); await new Promise(r=>setTimeout(r,10));
      dispatchEvent(new Event('appinstalled'));
      return [ev.defaultPrevented, height >= 44, window.prompted, q('#install-phone').hidden, q('#install-title').textContent];
    `),[true,true,true,true,'Noise is installed']);
    assert.deepEqual(await run(`
      settings.page('appearance');
      q('#theme-library [value=paper]').click();
      const label=q('#settings-toast-text').textContent;
      q('#theme-library [value=custom-1]').click();
      q('#settings-edit-theme').click(); q('#delete-theme').click();
      document.body.style.setProperty('--safe-bottom','32px');
      await Promise.all(q('#settings-editor').getAnimations().map(a=>a.finished));
      const undo=q('#settings-undo'), rect=undo.getBoundingClientRect();
      const gone = !q('#theme-library [value=custom-1]');
      undo.click();
      return [label,gone,rect.height>=44,rect.bottom<=innerHeight-32, q('#theme-library [value=custom-1]').checked];
    `), ['Theme: Paper',true,true,true,true]);
    await browser.send('Input.dispatchKeyEvent',{type:'keyDown',key:'Tab',code:'Tab',windowsVirtualKeyCode:9});
    await browser.send('Input.dispatchKeyEvent',{type:'keyUp',key:'Tab',code:'Tab',windowsVirtualKeyCode:9});
    assert.deepEqual(await run(`
      settings.page('keybinds');
      q('.kb-reset-all').click();
      const reset = q('.kb-reset-all').disabled;
      q('#settings-undo').click();
      return [q('[data-page=keybinds]').hidden, document.body.dataset.shortcutHints, reset,
        JSON.parse(localStorage.getItem('noise.keybinds.v1')).ptt, q('.kb-reset-all').disabled];
    `), [false,'on',true,'G',false]);
    await browser.send('Emulation.setEmulatedMedia',{features:[{name:'forced-colors',value:'active'}]});
    assert.deepEqual(await run(`
      settings.page('accessibility');
      const box = q('#shortcut-hints');
      box.focus();
      return [box.checked, box.offsetHeight >= 44, getComputedStyle(box).appearance, getComputedStyle(box).outlineStyle];
    `), [true,true,'auto','solid']);
    await browser.send('Emulation.setEmulatedMedia',{features:[]});
    await browser.send('Emulation.setDeviceMetricsOverride',{width:1240,height:800,deviceScaleFactor:1.5,mobile:false});
    await browser.navigate(url + '?win#windows');
    await wait('window.ready && !!window.__noiseDesktop');
    await run(`
      const draft = document.body.appendChild(document.createElement('textarea'));
      draft.focus(); draft.value='writing'; draft.dispatchEvent(new Event('input',{bubbles:true}));
      version.windows='2.0.1'; dispatchEvent(new Event('online'));
    `);
    await wait("!q('[data-page=desktop] .update-dot').hidden");
    assert.equal(await run("const draft = document.activeElement; draft.blur(); return draft.value"),'writing');
    await wait('q("#update-banner")?.open');
    for (const [width,height] of [[320,568],[844,390],[1240,800]]) {
      await browser.send('Emulation.setDeviceMetricsOverride',{width,height,deviceScaleFactor:1.5,mobile:false});
      assert.equal(await run(`
        const dialog=q('#update-banner');
        await Promise.all(dialog.getAnimations().map(a=>a.finished));
        return dialog.scrollWidth<=dialog.clientWidth && dialog.scrollHeight<=dialog.clientHeight &&
          [...dialog.querySelectorAll('button:not([hidden])')].every(b=>b.offsetHeight>=44);
      `),true);
    }
    await run("window.offer = {latest:'2.0.1',source:'host',canInstall:false}; q('#update-windows').click()");
    await wait("q('#update-message').textContent.includes('Settings')");
    assert.equal(await run("return window.prepared || 0"), 0);
    await run("window.offer = null; q('#update-windows').click()");
    await wait("q('#update-message').textContent.includes('cancelled')");
    await run("q('#update-banner').dispatchEvent(new Event('cancel')); q('#settings-editor').showModal(); settings.page('desktop')");
    assert.deepEqual(await run(`
      q('[data-settings=desktop] .review-update').click();
      const clean = !q('#update-message').textContent.includes('cancelled');
      const key = 'noise.update.skippedWindows.v1';
      const deferred = [sessionStorage.getItem(key),localStorage.getItem(key)];
      q('#update-skip').click();
      return [clean,...deferred,localStorage.getItem(key),q('[data-page=desktop] .update-dot').hidden];
    `),[true,'2.0.1',null,'2.0.1',false]);
    assert.deepEqual(await run(`
      const box = q('#desktop-update-status');
      const url='https://demo.example/download/Noise-Setup.exe';
      window.offer={current:'2.0.0',latest:'2.0.2',source:'host',canInstall:false,updateAvailable:true,
        url,host:{origin:'https://demo.example',url}};
      await settings.checkDesktopUpdates();
      const host = box.querySelector('a');
      host.click();
      const result = [host.textContent,window.externalUrl,!!box.querySelector('button')];
      offer.url = 'javascript:void(0)';
      await settings.checkDesktopUpdates();
      result.push(!box.querySelector('a,button') && box.textContent.includes('Check again later'));
      offer={current:'2.0.0',latest:'2.0.1+ui.2',source:'github',canInstall:false,updateAvailable:true,
        url:'https://github.com/jmpijll/noise/releases/tag/v2.0.1+ui.2'};
      await settings.checkDesktopUpdates();
      box.querySelector('a').click();
      result.push(window.externalUrl, !!box.querySelector('button'));
      await settings.updateWindows(offer.latest, box);
      return [...result,box.textContent.includes('manual download'),window.prepared];
    `),['Download from this server','https://demo.example/download/Noise-Setup.exe',false,true,
      'https://github.com/jmpijll/noise/releases/tag/v2.0.1+ui.2',false,true,1]);
    await run("window.offer = null; window.approve = true; await settings.checkDesktopUpdates(); q('#desktop-update-status button').click()");
    await wait("window.installedVersion === '2.0.1'");
    assert.deepEqual(browser.pageErrors, []);
  } finally { await browser.close(); server.close(); }
});
