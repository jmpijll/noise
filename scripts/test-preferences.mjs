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
    import { updateWindows, showWindowsUpdate } from './pwa.mjs';
    window.q = selector => document.querySelector(selector);
    window.settings = new Settings({}, {rank:'member', member_id:1}, async()=>{}, {});
    settings.updateWindows = updateWindows;
    settings.showWindowsUpdate = showWindowsUpdate;
    window.ready = true;
  </script>`);

async function withPreferences(exercise) {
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
    await exercise({browser,url,run,wait});
  } finally { await browser.close(); server.close(); }
}

test('phone preferences, Undo and Windows update choices', {timeout: 60000}, () =>
  withPreferences(async ({browser,url,run,wait}) => {
    await browser.send('Emulation.setDeviceMetricsOverride', {width:320,height:568,deviceScaleFactor:1.5,mobile:true});
    await browser.send('Emulation.setTouchEmulationEnabled', {enabled:true});
    // A phone by its own account: Settings asks the device, not the window.
    await browser.send('Emulation.setUserAgentOverride', {userAgent:'Mozilla/5.0 (Linux; Android 16; Phone) AppleWebKit/537.36 Chrome/140.0 Mobile Safari/537.36',platform:'Android'});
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
        q('#shortcut-hints').closest('.row').hidden, q('#install-card').checkVisibility()];`),
      ['phone','off',false,true,false,true,true,true,true]);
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
    // Keep :focus-visible measurable even when the headless target lacks OS focus.
    await browser.send('Emulation.setFocusEmulationEnabled', {enabled:true});
    await browser.send('Emulation.setEmulatedMedia',{features:[{name:'forced-colors',value:'active'}]});
    assert.deepEqual(await run(`
      settings.page('accessibility');
      const box = q('#shortcut-hints');
      box.focus();
      const face = getComputedStyle(box,'::before'), knob = getComputedStyle(box,'::after');
      return [box.checked, box.offsetHeight >= 44, getComputedStyle(box).appearance, face.outlineStyle,
        face.outlineColor !== 'rgba(0, 0, 0, 0)', face.backgroundColor !== knob.backgroundColor];
    `), [true,true,'none','solid',true,true]);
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
    assert.equal(await run("return q('#app-checks').hidden"),false);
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
    await run("window.offer = null; window.approve = true; await settings.checkDesktopUpdates(); q('#app-update-review').click()");
    await wait("q('#update-banner')?.open");
    await run("q('#update-windows').click()");
    await wait("window.installedVersion === '2.0.1'");
    assert.deepEqual(browser.pageErrors, []);
  }));

test('native Keybinds, login and Windows confirmation', {timeout: 90000}, () => withPreferences(async ({browser,url,run,wait}) => {
  await browser.send('Emulation.setDeviceMetricsOverride',{width:1024,height:768,deviceScaleFactor:1,mobile:false});
  await browser.send('Page.addScriptToEvaluateOnNewDocument',{source:`
    Object.defineProperty(navigator,'serviceWorker',{value:undefined});
    window.version={build:'1234567890abcdef'};
    window.fetch=async()=>({ok:true,json:async()=>version});
    window.calls=[];window.rejectChange=false;
    if(location.hash==='#mac'){
      Object.defineProperty(navigator,'userAgentData',{value:{platform:'macOS'}});
      window.__noiseDesktop={};
      window.keys={mute:{key:'KeyM',modifiers:['command','shift'],global:false},
        deafen:{key:'',modifiers:[],global:false},ptt:{key:'',modifiers:[],global:false}};
      window.login='off';
      window.noiseMac={features:['voiceHotkeys','startAtLogin'], request:async(method,p={})=>{
        calls.push([method,p]);
        if(method==='getHotkey')return keys[p.action];
        if(method==='hotkey'){
          if(rejectChange)throw Error('Another app uses that shortcut');
          return keys[p.action]={key:p.key,modifiers:p.modifiers,global:p.global};
        }
        if(method==='startAtLogin'){
          if('enabled' in p) login=p.enabled?'requiresApproval':'off';
          return login;
        }
      }};
    } else {
      window.activeCall=true;
      window.legacy=location.hash==='#legacy';
      window.startup=false;
      window.__noiseDesktop={
        getState:async()=>({version:'2.0.0',openServers:[],nativeUpdateConfirmation:!legacy,
          startAtLogin:legacy?undefined:startup,prefs:{launchOnStartup:startup}}),
        setStartAtLogin:legacy?undefined:async enabled=>{
          calls.push(['startup',enabled]); if(rejectChange)throw Error();return startup=enabled;
        },
        setPrefs:async p=>{calls.push(['prefs',p]);startup=p.launchOnStartup;return p},
        checkUpdates:async()=>{calls.push(['check']);return window.offer||{source:'github',latest:version.windows,canInstall:true}},
        prepareUpdate:async version=>{calls.push(['prepare',version]);return !!window.approve},
        installUpdate:async version=>{calls.push(['install',version]);return true}
      };
    }
  `});
  const setup=async kind=>{
    await browser.navigate('about:blank');
    await browser.navigate(url+(kind==='mac'?'':'?win')+'#'+kind);
    await wait('window.ready');
    await run("q('#settings-editor').showModal(); settings.page('desktop'); q('#desktop-advanced').open=true");
    await wait("q('#desktop-startup').checkVisibility()");
    assert.deepEqual(await run(`
      const toggles = [...document.querySelectorAll('#windows-keys input, #desktop-advanced input[type=checkbox]:not(#statusline-on,#share-details-on)')];
      return [toggles.length, toggles.every(e => e.matches('.sw[role=switch]') && e.labels?.length===1),
        q('#desktop-startup').getBoundingClientRect().left>q('#desktop-startup-name').getBoundingClientRect().left];
    `),[7,true,true]);
  };
  await setup('legacy');
  await run("q('#desktop-startup').click()");
  await wait("startup && !q('#desktop-startup').disabled");
  assert.deepEqual(await run('return calls'),[['prefs',{launchOnStartup:true}]]);
  await setup('windows');
  assert.deepEqual(await run('return calls'),[]);
  await run("q('#desktop-startup').click()");
  await wait("startup && !q('#desktop-startup').disabled");
  await run("rejectChange=true; q('#desktop-startup').click()");
  await wait("q('#desktop-startup').checked && !q('#desktop-startup').disabled");
  assert.deepEqual(await run('return calls'),[['startup',true],['startup',false]]);
  await run(`
    calls.length=0; window.updates=await import('./pwa.mjs');
    updates.setUpdateGuard(()=>!activeCall,async()=>!activeCall);
    version.windows='2.0.1';dispatchEvent(new Event('online'));
  `);
  await wait("calls.length && !q('#windows-offer').hidden");
  assert.deepEqual(await run(`
    return [q('#desktop-check-updates').checkVisibility(),q('#app-checks').hidden,
      ['#app-update-review','#windows-later','#windows-skip'].every(id=>q(id).checkVisibility()),
      q('#app-updates').querySelectorAll('button.btn-accent').length];
  `),[false,true,true,1]);
  assert.deepEqual(await run(`
    updates.renderUpdate();updates.renderUpdate();
    const button=q('[data-settings=desktop] .review-update');
    const before=button.disabled;
    activeCall=false;updates.renderUpdate();
    return [before,button.disabled,!!q('#update-banner'),calls,q('#windows-version').textContent];
  `),[true,false,false,[['check']],'Noise for Windows 2.0.0 → 2.0.1']);
  assert.deepEqual(await run(`
    window.review=q('[data-settings=desktop] .review-update');review.click();
    return [calls.at(-1),!!q('#update-banner')];
  `),[['prepare','2.0.1'],false]);
  await wait("q('#windows-progress').textContent.includes('cancelled')");
  await run("window.approve=true; review.click(); activeCall=true");
  await wait("q('#windows-progress').textContent.includes('paused')");
  assert.equal(await run("return calls.some(c=>c[0]==='install')"),false);
  await run("activeCall=false;updates.renderUpdate();review.click()");
  await wait("calls.at(-1)?.[0]==='install'");
  assert.deepEqual(await run(`
    q('#windows-later').click();q('#windows-skip').click();
    const key='noise.update.skippedWindows.v1';
    return [localStorage.getItem(key),sessionStorage.getItem(key),calls.filter(c=>c[0]==='check').length,
      calls.at(-1),q('[data-page=desktop] .update-dot').hidden];
  `),['2.0.1','2.0.1',1,['install','2.0.1'],false]);
  await run("calls.length=0;window.offer={source:'host',latest:'2.0.2',canInstall:true};version.windows='2.0.2';dispatchEvent(new Event('online'))");
  await wait("q('#desktop-update-status').textContent.includes('verify')");
  assert.deepEqual(await run('return calls'),[['check']]);
  assert.equal(await run("return q('#desktop-check-updates').checkVisibility() && !q('#app-update-review').checkVisibility()"),true);
  await run(`
    __noiseDesktop.openExternal=async url=>calls.push(['open',url]);
    const url='https://demo.example/download/Noise-Setup.exe';
    offer={current:'2.0.1',latest:'2.0.2',source:'host',canInstall:false,updateAvailable:true,
      url,host:{origin:'https://demo.example',url}};
    q('#desktop-check-updates').click();
  `);
  await wait("q('#desktop-update-status a')?.checkVisibility()");
  await run("q('#desktop-update-status a').click()");
  assert.deepEqual(await run('return calls'),[['check'],['check'],['open','https://demo.example/download/Noise-Setup.exe']]);
  await setup('mac');
  assert.deepEqual(await run(`
    settings.page('keybinds');
    return [calls.filter(c=>c[0]==='getHotkey').map(c=>c[1].action).sort(),
      calls.some(([m,p])=>m==='hotkey'||(m==='startAtLogin'&&'enabled' in p)),q('#mac-mute-settings').hidden];
  `),[['deafen','mute','ptt'],false,true]);
  await run(`
    window.scope=(id,global)=>{const s=q('#mac-'+id+'-scope');s.value=global?'global':'local';s.dispatchEvent(new Event('change'))};
    window.record=(id,key,code,metaKey=false)=>{const b=q('#binding-'+id);b.click();q('#binding-'+id).dispatchEvent(
      new KeyboardEvent('keydown',{key,code,metaKey,bubbles:true,cancelable:true}))};
    scope('mute',true);
  `);
  await wait("keys.mute.global");
  await run("record('ptt','F7','F7',true)");
  await wait("keys.ptt.key==='F7' && !q('#mac-ptt-scope').disabled");
  await run("scope('ptt',true)");
  await wait("keys.ptt.global");
  assert.deepEqual(await run(`
    const {macOwnsKey}=await import('./shortcuts.mjs');
    const press={code:'F7',metaKey:true};
    return [macOwnsKey(press,true),macOwnsKey(press,false),keys.ptt];
  `),[true,false,{key:'F7',modifiers:['command'],global:true}]);
  await run("record('ptt','F8','F8')");
  await wait("keys.ptt.key==='F8' && !keys.ptt.global");
  await run("rejectChange=true;scope('deafen',true)");
  await wait("q('[data-id=deafen] [role=alert]')?.textContent.includes('Another app')");
  assert.equal(await run("return q('#mac-deafen-scope').value"),'local');
  await run(`
    rejectChange=false; keys.deafen={key:'F9',modifiers:[],global:true};
    dispatchEvent(new CustomEvent('noise-mac',{detail:{type:'hotkey',action:'deafen'}}));
  `);
  await wait("q('#mac-deafen-scope').value==='global' && q('#binding-deafen').textContent.includes('F9')");
  await run("settings.page('desktop');q('#desktop-startup').click()");
  await wait("q('#desktop-startup').checked && q('#desktop-startup-help').checkVisibility()");
  await run("q('#desktop-startup').click()");
  await wait("!q('#desktop-startup').checked && q('#desktop-startup-help').hidden");
  await run("dispatchEvent(new CustomEvent('noise-mac',{detail:{type:'startAtLogin',state:'unavailable'}}))");
  assert.deepEqual(await run("return [q('#desktop-startup-row').hidden,q('#desktop-advanced').hidden, q('#statusline-on').checkVisibility()]"),[true,false,true]);
  assert.deepEqual(browser.pageErrors,[]);
}));

test('Mac verifies each distinct version hint once and keeps an offer on null', {timeout: 60000}, () => withPreferences(async ({browser,url,run,wait}) => {
  await browser.send('Page.addScriptToEvaluateOnNewDocument',{source:`
    Object.defineProperty(navigator,'serviceWorker',{value:undefined});
    window.version={build:'1234567890abcdef',windows:'2.4.0-rc.2',url:'https://example.invalid/'};
    window.fetch=async()=>({ok:true,json:async()=>version});
    window.__noiseDesktop={};
    window.hints=[];
    window.noiseMac={features:[],request:async(method,p)=>{
      if(method==='checkUpdate')return null;
      if(method==='updateHint'){
        hints.push(p);
        return p.version==='2.4.0-rc.2'?{version:'2.4.0-rc.3'}:null;
      }
    }};
  `});
  await browser.navigate(url);
  await wait('window.ready');
  await run("dispatchEvent(new Event('noise:mac-signed-in'))");
  await wait("q('#mac-update-status').textContent.includes('No updates')");
  assert.deepEqual(await run('return hints'), []);
  await run("q('#settings-editor').showModal();settings.page('desktop')");
  assert.deepEqual(await run(`
    const status=q('#mac-update-status').getBoundingClientRect(), check=q('#mac-check-updates').getBoundingClientRect();
    return [q('#desktop-note').hidden, q('#mac-check-updates').checkVisibility(),status.right<=check.left,status.top<check.bottom];
  `),[true,true,true,true]);
  await run("noiseMac.features=['updateHint'];dispatchEvent(new Event('online'))");
  await wait("q('#mac-update-status').textContent.includes('2.4.0-rc.3')");
  assert.deepEqual(await run('return hints'), [{ version:'2.4.0-rc.2' }]);
  for (const version of ['2.4.0-rc.2','2.4.0-rc.0','2.4.0-rc.1000','2.04.0','2.4.0','2.4.0-rc.2']) {
    await run(`version.windows=${JSON.stringify(version)};dispatchEvent(new Event('online'));await new Promise(r=>setTimeout(r,0))`);
  }
  assert.deepEqual(await run('return hints'), [{version:'2.4.0-rc.2'},{version:'2.4.0'}]);
  assert.match(await run("return q('#mac-update-status').textContent"), /2\.4\.0-rc\.3/);
  assert.deepEqual(await run(`
    const card=q('#app-updates');
    return [q('#mac-check-updates').checkVisibility(),q('#app-update-review').textContent,q('#app-update-more').checkVisibility(),
      card.querySelectorAll('button.btn-accent').length,q('#app-version').textContent,!!q('#update-banner')?.open];
  `),[false,'Update',true,1,'Noise 2.4.0-rc.3 is available',false]);
  await run(`
    const search=q('#settings-search');
    search.focus();
    search.value='review update';
    search.dispatchEvent(new Event('input',{bubbles:true}));
    search.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true,cancelable:true}));
  `);
  await wait("document.activeElement===q('#app-update-review')");
  await run("q('#app-update-more').focus()");
  const press = async (key, windowsVirtualKeyCode) => {
    for (const type of ['rawKeyDown','keyUp']) await browser.send('Input.dispatchKeyEvent', {type,key,code:key,windowsVirtualKeyCode});
  };
  await press('ArrowDown',40);
  await wait("document.activeElement===q('#app-update-skip')");
  await press('Escape',27);
  await wait("q('#settings-editor').open && document.activeElement===q('#app-update-more')");
  assert.equal(await run("return q('#app-update-more').getAttribute('aria-expanded')"),'false');
  await run("q('#app-update-more').click()");
  await wait("document.activeElement===q('#app-update-skip')");
  assert.equal(await run("return q('#app-update-more').getAttribute('aria-expanded')"),'true');
  await run("q('#app-update-skip').click()");
  assert.deepEqual(await run(`
    return [localStorage.getItem('noise.update.skippedMac.v1'),q('#app-update-more').hidden,
      q('#app-update-menu').matches(':popover-open'),document.activeElement===q('#app-update-review'),
      q('[data-page=desktop] .update-dot').hidden];
  `),['2.4.0-rc.3',true,false,true,false]);
  await run("q('#app-update-review').click()");
  await wait("q('#update-banner')?.open");
  assert.equal(await run("return q('#update-mac').textContent"),'Update and restart');
  await run("q('#update-later').click()");
  await wait("!q('#update-banner').open");
  await run("dispatchEvent(new Event('noise:session-cleared'));version.windows='2.5.0';dispatchEvent(new Event('online'))");
  assert.equal(await run('return hints.length'), 2);
  assert.deepEqual(browser.pageErrors,[]);
}));

test('settings, permissions and dialogs keep a round switch inside the tap target', {timeout: 90000}, () =>
  withPreferences(async ({browser,url,run,wait}) => {
    await browser.send('Emulation.setDeviceMetricsOverride', {width:390,height:844,deviceScaleFactor:1.5,mobile:true});
    await browser.send('Emulation.setTouchEmulationEnabled', {enabled:true});
    await browser.send('Page.addScriptToEvaluateOnNewDocument',{source:`
      Object.defineProperty(navigator,'serviceWorker',{value:undefined});
      window.fetch=async()=>({ok:true,json:async()=>({build:'1234567890abcdef'})});
    `});
    await browser.navigate(url);
    await wait('window.ready');
    await run(`
      q('#settings-editor').showModal(); settings.page('notif');
      const control = q('#prefs-sounds');
      for (const kind of ['roles-editor','mgmt-dialog']) {
        const panel = document.createElement('div'), copy = control.cloneNode();
        panel.className = kind;
        copy.id = 'test-' + kind;
        panel.append(copy);
        (kind === 'roles-editor' ? control.closest('.card') : document.body).append(panel);
      }
    `);
    await run("await Promise.all(q('#settings-editor').getAnimations().map(a=>a.finished.catch(()=>{})))");
    await browser.send('DOM.enable');
    const {root} = await browser.send('DOM.getDocument');
    const box = async node => {
      const {model:{border}} = await browser.send('DOM.getBoxModel', {backendNodeId:node.backendNodeId});
      return {x:border[0],y:border[1],w:border[2]-border[0],h:border[5]-border[1]};
    };
    async function shape(selector, on) {
      const {nodeId} = await browser.send('DOM.querySelector', {nodeId:root.nodeId,selector});
      const {node} = await browser.send('DOM.describeNode', {nodeId,depth:1});
      const face = type => box(node.pseudoElements.find(el=>el.pseudoType===type));
      const [hit, track, knob] = await Promise.all([box(node),face('before'),face('after')]);
      // CDP returns transformed quads in fractional CSS pixels at 150%.
      const near = (a,b) => Math.abs(a-b) < 0.25;
      assert.ok(hit.w>=43.75 && hit.h>=43.75, JSON.stringify({selector,hit}));
      assert.ok(near(track.w,36) && near(track.h,20) && near(knob.w,16) && near(knob.h,16));
      assert.ok(near(track.x-hit.x,(hit.w-track.w)/2) && near(track.y-hit.y,(hit.h-track.h)/2));
      assert.ok(near(knob.x-track.x,on?18:2) && near(knob.y-track.y,2));
      assert.ok(await run(`
        const control = q('${selector}');
        const track = getComputedStyle(control,'::before'), knob = getComputedStyle(control,'::after');
        return control.offsetWidth >= 44 && control.offsetHeight >= 44 && [track,knob].every(s => !s.borderRadius.includes('%') &&
          parseFloat(s.borderRadius) >= parseFloat(s.height)/2) &&
          track.backgroundColor !== knob.backgroundColor && track.backgroundClip !== 'content-box';
      `),selector);
    }
    for (const theme of ['dark','light','nord','ocean','afterglow','aurora','dusk','contrast','paper','forced']) {
      const forced = theme === 'forced';
      await browser.send('Emulation.setEmulatedMedia',{features:[
        {name:'prefers-reduced-motion',value:'reduce'}, {name:'forced-colors',value:forced?'active':'none'},
      ]});
      await run(`document.documentElement.dataset.theme = document.body.dataset.theme = '${forced?'dark':theme}'`);
      for (const on of [false,true]) {
        await run(`q('#prefs-sounds').checked=${on}; q('#prefs-sounds').disabled=false; q('#prefs-sounds').focus()`);
        await shape('#prefs-sounds', on);
        assert.equal(await run("return getComputedStyle(q('#prefs-sounds'),'::before').outlineStyle"), 'solid');
        await run("q('#prefs-sounds').disabled=true");
        await shape('#prefs-sounds', on);
      }
      for (const selector of ['#test-roles-editor','#test-mgmt-dialog']) await shape(selector,true);
    }
    assert.deepEqual(browser.pageErrors,[]);
  }));

test('phone settings keep the switch beside its label, with status and retry in reading order', {timeout: 60000}, () =>
  withPreferences(async ({browser,url,run,wait}) => {
    await browser.send('Emulation.setTouchEmulationEnabled', {enabled:true});
    await browser.send('Page.addScriptToEvaluateOnNewDocument',{source:`
      Object.defineProperty(navigator,'serviceWorker',{value:undefined});
      window.fetch=async()=>({ok:true,json:async()=>({build:'1234567890abcdef'})});
    `});
    await browser.navigate(url);
    await wait('window.ready');
    await run(`
      q('#settings-editor').showModal(); settings.page('notif');
      q('#notif-phone').closest('.row').hidden=q('#notif-phone').hidden=q('#notif-phone-retry').hidden=false;
      q('#notif-phone-state').textContent='Couldn’t check phone notifications.';
      await Promise.all(q('#settings-editor').getAnimations().map(a=>a.finished.catch(()=>{})));
    `);
    for (const width of [320,390,680]) {
      await browser.send('Emulation.setDeviceMetricsOverride', {width,height:844,deviceScaleFactor:1,mobile:true});
      await wait("document.body.dataset.layout==='phone'");
      const checks = await run(`
        const rect = s => q(s).getBoundingClientRect();
        const label=rect('#sr-phone-notify'), status=rect('#notif-phone-state'), sw=rect('#notif-phone');
        const retry=rect('#notif-phone-retry'), row=rect('#channel-notifications');
        return {
          aligned: label.right <= sw.left && label.top < sw.bottom && status.top >= label.bottom,
          retry: retry.top >= sw.bottom && retry.top >= status.bottom && q('#notif-phone-retry').offsetHeight>=44 && Math.abs(retry.right-sw.right)<0.5,
          channels: row.height>=44 && row.width>=sw.right-label.left && q('#channel-notifications').matches('button.row') &&
            q('#channel-notifications > svg use').getAttribute('href') === '#i-right' && q('#channel-notifications .scope').checkVisibility(),
          sounds: rect('#prefs-sounds').right===sw.right && rect('#cue-volume').top>=rect('#sr-cv').bottom,
          fits: q('[data-settings=notif]').scrollWidth<=q('[data-settings=notif]').clientWidth
        };
      `);
      assert.deepEqual(checks,{aligned:true,retry:true,channels:true,sounds:true,fits:true},width+'px '+JSON.stringify(checks));
    }
    assert.deepEqual(browser.pageErrors,[]);
  }));
