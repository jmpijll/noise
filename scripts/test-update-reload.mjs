// Real page navigations with a controlled service worker registration. The
// second document may still be served by A even though B has just taken over.
// Only the skip-waiting deadline is advanced. No real worker or account.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import { launchBrowser } from './browser/cdp.mjs';

const root = new URL('../src/browser/', import.meta.url);
const A = '1234567890abcdef', B = 'fedcba0987654321', C = 'abcdef1234567890';
function page(scenario, load) {
  const claimed = load >= 3 || (load === 2 && ['during','voice','connecting'].includes(scenario));
  return `<!doctype html><meta name="noise-build" content="${load >= 3 && scenario!=='stale' ? B : A}">
    <textarea id="draft"></textarea><button class="review-update" hidden>Review</button>
    <script>
    window.loadNumber = ${load};
    window.scenario = ${JSON.stringify(scenario)};
    if (scenario==='unavailable') Object.defineProperty(window,'sessionStorage',{get(){throw Error('denied')}});
    if (scenario==='unwritable') history.replaceState=()=>{throw Error('denied')};
    window.safe = true;
    window.sent = 0;
    window.prepared = Number(localStorage.prepared || 0);
    window.call = ['voice','connecting','changed','refuse'].includes(scenario) ?
      {voiceId:1, transfer:loadNumber===1 ? null : {reload:true}} : null;
    if (scenario==='connecting' && loadNumber===2) call.net='connecting';
    const schedule = window.setTimeout;
    window.setTimeout = (fn, delay, ...args) => {
      if (delay!==10000) return schedule(fn,delay,...args);
      window.expire = fn;
    };
    function worker(version) {
      return Object.assign(new EventTarget(), {
        postMessage({type},ports) {
          if (type==='version') ports[0].postMessage({type,version});
          if (type==='skip-waiting') window.sent++;
        }
      });
    }
    const a=worker('${A}'), b=worker('${B}');
    const reg=Object.assign(new EventTarget(),{
      active:${claimed?'b':'a'}, waiting:${claimed?'null':'b'}, update:async()=>{}
    });
    const sw=Object.assign(new EventTarget(),{controller:reg.active,register:async()=>reg});
    Object.defineProperty(navigator,'serviceWorker',{value:sw});
    window.replaceWaiting=()=>{ reg.waiting=worker('${C}'); reg.dispatchEvent(new Event('updatefound')); };
    window.activate=()=>{
      sw.controller=reg.active=b;
      reg.waiting=null;
      sw.dispatchEvent(new Event('controllerchange'));
    };
    </script><script type="module">
    import {setUpdateGuard, renderUpdate} from './pwa.mjs';
    window.joined = () => { call.net=''; renderUpdate(); };
    setUpdateGuard(()=>safe && !call,async()=>safe && !call,()=>call,c=>{
      if (c!==call || scenario==='refuse') return false;
      if (c.net==='connecting') localStorage.interrupted='yes';
      localStorage.prepared=String(++window.prepared);
      return true;
    });
    window.ready=true;
    </script>`;
}

async function exercise(scenario, check) {
  let loads = 0;
  const server = http.createServer((req,res)=>{
    res.setHeader('Cache-Control','no-store');
    if (req.url==='/client/') {
      res.setHeader('Content-Type','text/html');
      res.end(page(scenario,++loads));
    } else if (req.url==='/client/version.json') {
      res.setHeader('Content-Type','application/json');
      res.end(JSON.stringify({build:B}));
    } else if (/^\/client\/[a-z0-9.-]+\.mjs$/.test(req.url)) {
      res.setHeader('Content-Type','text/javascript');
      res.end(fs.readFileSync(new URL(req.url.slice('/client/'.length), root)));
    } else { res.writeHead(404); res.end(); }
  });
  const browser = await launchBrowser({label:'worker-reload-'+scenario});
  const read = expr => browser.evaluate(expr);
  const wait = async expr => {
    const until = Date.now()+12000;
    do {
      if (await read(expr).catch(()=>false)) return;
      await new Promise(resolve=>setTimeout(resolve,45));
    } while (Date.now()<until);
    const status = await read("document.querySelector('#update-message')?.textContent").catch(()=>null);
    assert.fail(expr+' / loads '+loads+' / '+status+' / '+browser.pageErrors.join(', '));
  };
  const press = async () => {
    await read("document.querySelector('#update-reload').click()");
    await wait('sent===1 && !!window.expire');
  };
  try {
    await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
    await browser.navigate('http://127.0.0.1:'+server.address().port+'/client/');
    await wait("window.ready && document.querySelector('#update-banner')?.open");
    await check({read,wait,press,loads:()=>loads});
    assert.deepEqual(browser.pageErrors,[]);
  } finally { await browser.close(); server.close(); }
}

const failed = "document.querySelector('#update-message')?.textContent.includes('Reload didn’t finish')";
const finished = "window.ready && loadNumber===3 && document.querySelector('meta[name=noise-build]').content==='"+B+"'";
const message = "document.querySelector('#update-message')?.textContent";
for (const scenario of ['stuck','unavailable']) {
  test(`a stuck worker gets one fallback reload (${scenario==='unavailable'?'no session storage':'ordinary storage'})`, {timeout:60000}, ()=>
    exercise(scenario, async ({read, wait, press, loads})=>{
      await press();
      await read('expire();void 0');
      await wait('loadNumber===2 && '+failed);
      await press();
      await read('expire();void 0');
      await wait(failed);
      assert.equal(loads(),2);
    }));
}
test('a different waiting build gets its own attempt', {timeout:60000}, ()=>
  exercise('replacement', async ({read,wait,press,loads})=>{
    await press();
    await read('expire();void 0');
    await wait('loadNumber===2 && '+failed);
    await read('replaceWaiting()');
    await press();
    await read('expire();void 0');
    await wait('window.ready && loadNumber===3');
    assert.equal(loads(),3);
  }));
test('a stale response to the finishing reload cannot start a loop', {timeout:60000}, ()=>
  exercise('stale', async ({read,wait,press,loads})=>{
    await press();
    await read('expire();void 0');
    await wait('loadNumber===2 && '+failed);
    await read('activate()');
    await wait('loadNumber===3 && '+failed);
    assert.equal(loads(),3);
  }));
test('a browser that refuses the retry marker stays on the page', {timeout:60000}, ()=>
  exercise('unwritable', async ({read,wait,press,loads})=>{
    await press();
    await read('expire();void 0');
    await wait(failed);
    assert.equal(loads(),1);
  }));
test('the finishing reload waits for the resumed audio connection', {timeout:60000}, ()=>
  exercise('connecting', async ({read,wait,press})=>{
    await press();
    await read('expire();void 0');
    await wait("window.ready && loadNumber>=2 && (history.state?.noiseReload?.finished || loadNumber===3)");
    await read("if(loadNumber===2) joined()");
    await wait(finished);
    assert.deepEqual(await read("[prepared,localStorage.interrupted||'']"),[2,'']);
  }));
for (const scenario of ['late','during','voice']) {
  test('finish on the new build after the first reload, '+scenario, {timeout:60000}, ()=>
    exercise(scenario, async ({read, wait, press, loads})=>{
      await press();
      await read('expire();void 0');
      if (scenario==='late') {
        await wait('loadNumber===2 && '+failed);
        await read('activate()');
      }
      await wait(finished);
      assert.equal(loads(),3);
      assert.equal(await read('prepared'), scenario==='voice'?2:0);
      assert.equal(await read("!!document.querySelector('#update-banner')?.open"),false);
    }));
}
for (const scenario of ['changed','refuse','draft']) {
  test('a waiting worker cannot bypass the reload guard, '+scenario, {timeout:60000}, ()=>
    exercise(scenario, async ({read,wait,press,loads})=>{
      await press();
      if (scenario==='changed') await read('window.call={voiceId:2};void 0');
      if (scenario==='draft') await read("draft.value='unsent';draft.dispatchEvent(new Event('input',{bubbles:true}))");
      await read('expire();void 0');
      await wait("!document.querySelector('#update-reload').disabled");
      await read('activate()');
      await wait("!document.querySelector('#update-reload').disabled");
      // Reopen the offer so the timeout itself cannot mask its cause.
      await read("document.querySelector('#update-later').click(); document.querySelector('.review-update').click()");
      assert.doesNotMatch(await read(message), /another tab/);
      assert.equal(await read('prepared'),0);
      assert.equal(loads(),1);
    }));
}
test('another tab taking over still prompts for reload', {timeout:60000}, ()=>
  exercise('other', async ({read,wait,loads})=>{
    await read('activate()');
    await wait(message+".includes('another tab')");
    assert.equal(loads(),1);
  }));
