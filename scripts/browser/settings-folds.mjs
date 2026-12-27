// Headless synthetic host. Check the actual focus, nested disclosures, saved
// choices, permission gates and the one-press invite and manual fallback.
import assert from 'node:assert/strict';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { launchBrowser } from './cdp.mjs';
import { poller, click } from './util.mjs';

installCleanup();
const {waitFor} = poller(90, 18000);
const h = await startDevUi({port:0, seed:'demo', voice:true, fixture:'voice', sessionFile:false,
  binary:process.env.NOISE_TEST_SERVER_BINARY || (process.argv.includes('--binary') ? process.argv[process.argv.indexOf('--binary')+1] : undefined), log:()=>{}});
let page;
const read = script => page.evaluate(script);
const until = (name, script) => waitFor(page, name, script);
const press = selector => click(page, selector);
const find = (label, target) => read(`(() => {
  const box=q('#settings-search');
  box.focus(); box.value=${JSON.stringify(label)}; box.dispatchEvent(new Event('input'));
  return !!q('#settings-results [data-target="${target}"]');
})()`);
async function jump(label, target, focus) {
  assert.ok(await find(label, target), 'search result for ' + label);
  await press('#settings-results [data-target="' + target + '"]');
  await until('focus on ' + target, `(() => {
    const a=document.activeElement, t=document.getElementById('${target}');
    return !!t && a.checkVisibility() && (${focus || 'a === t || t.contains(a)'});
  })()`);
}
const setup = `
window.q=s=>document.querySelector(s);
window.errors=[];
addEventListener('error',e=>errors.push(e.message));
addEventListener('unhandledrejection',e=>errors.push(String(e.reason)));
window.clipCalls=0; window.resetCalls=0;
Object.defineProperty(navigator,'clipboard',{value:{writeText:async text=>{
  clipCalls++;
  if (window.deny) throw new DOMException('Denied','NotAllowedError');
  window.copied=text;
}}});
window.micRequests=0;
navigator.mediaDevices.getUserMedia=async()=>{ micRequests++; throw Error('unexpected microphone request') };
localStorage.setItem('noise.web.media.v1', JSON.stringify({codec:'vp9',fps:30,resolution:1080,audio:false,streamReports:false,echo:true,agc:false,interactionSounds:false}));
`;
async function start(kind, account, bridge) {
  page = await launchBrowser({label:'settings-folds-'+kind, headless:true, disableGpu:true, startupTimeoutMs:55000});
  await page.send('Emulation.setDeviceMetricsOverride', {width:1024,height:768,deviceScaleFactor:1,mobile:false});
  await page.send('Page.addScriptToEvaluateOnNewDocument', {source:setup+bridge});
  await page.navigate(h.signInUrl(account));
  await until('signed in', "!!q('#feed .post') && !!q('.voice-channel')");
  await press('#open-settings');
  await until('settings open', "q('#settings-editor').open");
}
async function finish() {
  assert.equal(await read('micRequests'),0);
  assert.deepEqual(await read('errors'),[]);
  await page.close();
  page=null;
}

try {
  await start('windows','jamie',`
    const prefs={globalHotkeys:true,pttEnabled:false,pttLabel:'Right Alt',pttVk:165,gameOverlay:'off'};
    window.__noiseDesktop={getState:async()=>({version:'2.4.0',servers:[],prefs,nativeShareAvailable:true}),
      capturePttKey:async()=>({pttLabel:'Mouse 4',pttVk:5}),setPrefs:async changes=>({prefs:Object.assign(prefs,changes)}),
      resetSitePermissions:async()=>{resetCalls++;return resetCalls>1;},reportGameOverlay(){},reportUnread(){},nativeWatchCodecs:async()=>[]};
  `);
  assert.equal(await read("!!q('.settings-fold[open]') || !q('#prefs-more').hidden"), false);
  await jump('logout','logout');
  await jump('Noise ID','noise-id-card');
  await jump('change password','pw-current');
  await jump('server address','connection-host');
  await jump('echo cancellation','prefs-echo');
  assert.equal(await read("q('#prefs-echo').checked && !q('#prefs-agc').checked && !q('#prefs-more').hidden"),true);
  assert.equal(await find('When joining voice','join-mode'),false);
  assert.deepEqual(await read("[...document.querySelectorAll('.settings-pages [data-page]:not([hidden]) .jl')].map(e=>e.textContent)"),
    ['Account', 'Voice & video', 'Notifications', 'Appearance', 'Keybinds', 'Accessibility', 'App & support',
      'Overview', 'Channels', 'People', 'Emoji & sounds']);
  await jump('output','audio-output');
  await jump('Voice & audio','prefs-input');
  await jump('Streaming','share-resolution');
  assert.ok(await read("!q('#prefs-more').hidden && q('#share-resolution').closest('[data-settings]').dataset.settings==='media'"));
  await jump('Default stream volume','game-volume');
  await jump('account devices','profile-name');
  await jump('Someone joins your channel','cue-memberJoin');
  assert.equal(await read("q('#notification-advanced').open && q('#voice-cues').parentElement.open"), true);
  await jump('Link copied','cue-copy');
  assert.ok(await read("q('#interaction-cues').parentElement.open"));
  await jump('external previews','chat-external-previews');
  await jump('frame rate','share-fps');
  assert.deepEqual(await read("[q('[name=share-fps]:checked').value, q('#share-audio').checked, q('#stream-reports').checked]"),['30',false,false]);
  await jump('animations','reduce-motion');
  await jump('connection stats','statusline-on');
  await jump('private channel','channel-private');
  await press('[data-page=members]');
  await press('#people-access > summary');
  await until('default role', "!!q('#role-advanced')");
  assert.deepEqual(await read(`(() => {
    const group=q('#role-advanced'), summary=group.querySelector('summary');
    const routine=q('#role-permission-view_channels'), row=routine.closest('.mgmt-switch');
    const help=row.querySelector('small'), button=row.querySelector('button');
    const original=routine.checked, hidden=help.hidden;
    button.click();
    const shown=!help.hidden && button.getAttribute('aria-expanded')==='true' && button.getAttribute('aria-controls')===help.id;
    button.click();
    const admin=q('#role-permission-administrator').closest('.mgmt-switch');
    return [group.open,summary.firstChild.textContent.trim(),Number(summary.querySelector('small').textContent)===group.querySelectorAll('input[data-perm]').length,
      button.getAttribute('aria-label'),hidden,shown,help.hidden,routine.checked===original,
      admin.querySelector('small').checkVisibility(),!admin.querySelector('.setting-info')];
  })()`),[true,'Permissions',true,'About View channels',true,true,true,true,true,true]);
  await press('#role-advanced > summary');
  assert.equal(await read("q('#role-advanced').open"),false);
  await jump('Administrator','role-permission-administrator');
  assert.ok(await read("q('#role-advanced').open"));
  // Drive the real page with the same successful and broken checks, changing
  // only the host's health snapshot. No release check or test is requested.
  await read(`(() => {
    const real = window.fetch;
    window.broken=false;
    window.fetch=async (url, init) => {
      const response=await real(url,init);
      if (typeof init?.body!=='string' || !init.body.includes('"area":"health"') || !init.body.includes('"op":"overview"')) return response;
      const body=await response.json(), d=body.result;
      const check=(id,state,detail)=>({id,label:id,source:'server',endpoint:'—',state,detail});
      d.checks=[check('native','untested','no test'),check('gifs','warn','optional'),check('https:a.example:443','ok','reachable')];
      if (broken) d.checks.push({...check('https:b.example:443','failed','TLS failed'),endpoint:'b.example:443'},check('webrtc','warn','off · set NOISE_RTC_ADDR'));
      d.summary=broken?{state:'failed',text:'1 check failed'}:{state:'untested',text:'1 check untested'};
      d.volume={writable:true}; d.storage={warning:false}; d.video.budget_kbps=null;
      return new Response(JSON.stringify(body),{headers:{'content-type':'application/json'}});
    };
    q('[data-page=health]').click();
  })()`);
  await until('health overview',"q('.health-view')?.dataset.health==='ready'");
  assert.deepEqual(await read(`[q('#health-advanced summary').firstChild.textContent.trim(),q('#health-advanced').open,
    [...document.querySelectorAll('.hl-kpi')].filter(e=>e.checkVisibility()).length,q('.hl-upd').checkVisibility(),
    q('[data-slot=alerts]').hidden,['.hl-chart','.hl-checks','.hl-backup','#health-streams'].every(s=>!q(s).checkVisibility())]`),
    ['Details',false,4,true,true,true]);
  assert.deepEqual(await read("[...document.querySelectorAll('.hl-kpi small')].map(e=>e.textContent)"),
    ['Online now','Live streams','Upload','Server']);
  const about = '.hl-upd [aria-controls="health-update-info"]';
  assert.equal(await read("q('#health-update-info').hidden"), true);
  await press(about);
  assert.deepEqual(await read(`[q('#health-update-info').checkVisibility(), q('#health-update-info').textContent.includes('GitHub'),
    q('.hl-upd .setting-info').getAttribute('aria-expanded'), q('[data-action=check-update]').disabled]`), [true,true,'true',false]);
  await press(about);
  assert.equal(await read("q('#health-update-info').hidden"), true);
  await read("window.broken=true; dispatchEvent(new Event('online'))");
  await until('visible fixes',"q('[data-slot=alerts]')?.innerText.includes('b.example:443')");
  assert.deepEqual(await read(`[q('#health-advanced').open,document.querySelectorAll('[data-slot=alerts] .hl-chk').length,
    q('[data-slot=alerts]').innerText.includes('certificate'),q('[data-slot=alerts]').innerText.includes('NOISE_RTC_ADDR')]`),[false,2,true,true]);
  await press('#health-advanced > summary');
  assert.ok(await read(`q('#health-upload-meaning').checkVisibility() && q('#health-upload-meaning').textContent.includes('each viewer')
    && q('#health-server-meaning').checkVisibility() && q('#health-server-meaning').textContent.includes('container')`));
  assert.ok(await read("q('.hl-checks').checkVisibility() && q('[data-slot=alerts]').checkVisibility()"));
  await read("window.broken=false; dispatchEvent(new Event('online'))");
  await until('fixes clear without closing Details',"q('[data-slot=alerts]').hidden && q('#health-advanced').open");
  await press('#health-advanced > summary');
  console.log('PASS visible server readings and fixes, retained Details, permission help and default expansion');
  await jump('recovery steps','health-steps');
  assert.ok(await read("q('#health-advanced').open && q('#health-steps').open"));
  await jump('IndexedDB','fact-indexeddb-api');
  assert.ok(await read("q('#diag-advanced').open && !q('#diag-count') && q('#diag-list').children.length>=30"));
  await jump('default avatar','profile-default','a.contains(t) && t.disabled');
  console.log('PASS search reaches nested, disabled, dynamic and aliased controls with saved preferences intact');
  await jump('Reset microphone','desktop-permissions');
  await press('#desktop-permissions');
  await until('permission refusal', "q('#desktop-reset-status').textContent.includes('Couldn’t')");
  await press('#desktop-permissions');
  await until('permission reset', "resetCalls===2 && q('#desktop-reset-status').textContent === 'Permissions reset.'");
  await jump('global push','kb-ptt-global');
  await press('#kb-ptt-global');
  await until('record while off', "q('#kb-ptt-global').textContent==='Mouse 4' && !q('#desktop-ptt').checked");
  await press('#desktop-ptt');
  await until('global toggle', "q('#desktop-ptt').checked && q('#kb-ptt-global').textContent==='Mouse 4'");
  assert.equal(await read("!!q('#desktop-ptt-key')"),false);
  console.log('PASS Windows reset, retry, and recording without enabling global push-to-talk');
  await press('#settings-close');
  await until('settings closed',"!q('#settings-editor').open");
  await read("q('#side-invite').click()");
  await until('editor',"q('#invite-editor').open");
  assert.ok(await read("!q('#invite-advanced').open && q('#invite-uses').value==='1' && q('#invite-limits').textContent.includes('1 use')"));
  const calls = await read('clipCalls');
  await press('#make-invite');
  await until('one copy', "q('#invite-status').textContent==='Link copied.'");
  assert.equal(await read('clipCalls'),calls+1);
  assert.ok(await read("!!window.copied && window.copied===q('#share-link').value && q('#copy-invite').textContent==='Copy again'"));
  await press('#close-invite');
  await read("window.deny=true; q('#side-invite').click()");
  await until('new invite', "q('#invite-editor').open && q('#share-link').value===''");
  await press('#invite-advanced summary');
  await read("q('#invite-uses').value='3'; q('#invite-uses').dispatchEvent(new Event('input',{bubbles:true}))");
  await press('#make-invite');
  await until('copy fallback', "document.activeElement===q('#share-link') && q('#share-link').selectionEnd===q('#share-link').value.length && q('#share-link').selectionEnd>0");
  assert.ok(await read("q('#invite-limits').textContent.includes('3 uses') && !q('#copy-invite').disabled"));
  await read('window.deny=false');
  await press('#copy-invite');
  await until('copied manually', "q('#invite-status').textContent==='Link copied.'");
  await press('#close-invite');
  await press('#open-settings');
  await press('.settings-pages [data-page=members]');
  await press('#people-invites > summary');
  await until('invite rows', "!!q('#invite-management form') && q('#invite-management').textContent.includes('0/3 uses')");
  const which = await read(`(() => {
    const row=[...document.querySelectorAll('#invite-management form')].find(e=>e.innerText.includes('0/3 uses'));
    row.id='test-revoke';
    return row.querySelector('b').textContent;
  })()`);
  assert.match(which,/Invite from .+ \(#\d+\)/);
  assert.ok(await read("!q('#invite-management').innerText.includes(window.copied)"));
  await press('#test-revoke button');
  await until('confirmation', "!!q('.ask-dialog[open]')");
  assert.ok(await read("q('.ask-dialog').innerText.includes('0/3 uses') && document.activeElement.textContent==='Cancel'"));
  await press('.ask-dialog button:first-child');
  assert.ok(await read("!!q('#test-revoke')"));
  await press('#test-revoke button');
  await press('.ask-ok');
  await until('only selected revoked', "!q('#test-revoke') && !!q('#invite-management form')");
  console.log('PASS one-press invite, manual fallback, changed limit, named rows, cancel and exact revoke');
  await finish();

  await start('mac','mara',`
    window.noiseMac={features:['gameOverlay'],request:async(method,value)=>method==='gameOverlay'?value.corner||'top-right':method==='outputName'?'Speakers':method==='notificationState'?{enabled:false,offered:true}:true};
    window.__noiseDesktop={saveSession:async()=>true,loadSession:async()=>null,clearSession:async()=>true,discardExpiredSession:async()=>true};
  `);
  assert.equal(await find('Reset microphone','desktop-permissions'),false);
  assert.equal(await find('recovery steps','health-steps'),false);
  await jump('overlay','desktop-overlay');
  await jump('codec','share-codec');
  assert.deepEqual(await read("[...document.querySelectorAll('[name=share-codec]')].filter(e=>!e.disabled&&e.checkVisibility()).map(e=>e.value)"),['auto','h265','h264']);
  assert.ok(await read("q('[name=share-codec]:checked').value==='auto' && !q('#share-audio').checked && JSON.parse(localStorage.getItem('noise.web.media.v1')).codec==='vp9'"));
  console.log('PASS Mac overlay, codec filtering, saved audio and privilege gates');
  await finish();
} finally {
  await page?.close();
  await h.close();
}
