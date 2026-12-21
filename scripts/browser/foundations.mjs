// Offline comparison only. No account, microphone or playback needed.
import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import { launchBrowser } from './cdp.mjs';

const page = await launchBrowser({ label: 'foundations', disableGpu: true });
const out = process.env.NOISE_DESIGN_SHOTS;
const read = code => page.evaluate(code);
try {
  await page.navigate(new URL('../../docs/design-system/quickfire/foundations.html', import.meta.url).href);
  await read('document.fonts.ready.then(()=>true)');
  if (out) await mkdir(out, { recursive:true });
  for (const [width,layout,scale] of [[728,'regular',1],[1240,'windows',1.5],[390,'phone',1],[320,'phone',1.5]]) {
    await page.send('Emulation.setDeviceMetricsOverride', { width,height:920,deviceScaleFactor:scale,mobile:layout==='phone' });
    await read(`$('layout').value='${layout}';resize();render();true`);
    for (const theme of ['dark','light','contrast']) {
      const frames = await read(`(async()=>{
        document.documentElement.dataset.theme='${theme}';
        await document.fonts.ready;
        return Array.from(document.querySelectorAll('article'),a=>{
          const el=a.querySelector('.frame');
          const {x,y,width,height}=el.getBoundingClientRect();
          return { id:a.parentElement.id+a.dataset.option, x:x+scrollX,y:y+scrollY,width,height,
            clipped:[...el.querySelectorAll('.card,.row,.ctl,.btn,.seg2')].some(n=>n.scrollWidth>n.clientWidth+1),
            phoneSmall:[...el.querySelectorAll('.btn,select')].some(n=>n.offsetHeight<44||n.offsetWidth<44),
            caption:el.querySelector('.caption').offsetHeight };
        });
      })()`);
      assert.equal(frames.length,9);
      assert.ok(await read('document.documentElement.scrollHeight >= document.querySelector("main").offsetHeight'));
      if (layout!=='phone') {
        const sizes=await read(`[...document.querySelectorAll('#W122 .sel')].map(el=>el.offsetWidth)`);
        assert.deepEqual(sizes,[220,220,256,256,292,292]);
      }
      for(const {id,x,y,width:w,height,clipped,phoneSmall,caption} of frames) {
        if (out && theme==='dark' && scale===1) {
          const clip={x,y,width:w,height,scale:1};
          const {data}=await page.send('Page.captureScreenshot',{format:'png',clip,captureBeyondViewport:true});
          await writeFile(out+'/'+id+'-'+width+'.png',Buffer.from(data,'base64'));
        }
        assert.equal(clipped,false,id+' overflow at '+width);
        assert.equal(caption,layout==='windows'?52:0);
        if (layout==='phone') assert.equal(phoneSmall,false,id+' touch size at '+width);
      }
    }
    assert.equal(await read(`(()=>{
      const info=document.querySelector('#W121 .info');
      info.focus();info.click();
      const shown=!$(info.getAttribute('aria-controls')).hidden && document.activeElement===info;
      const test=document.querySelector('#W122 .variant-C .sample-test');
      test.click();
      const manual=document.querySelector('#W123 .variant-A');
      manual.querySelector('button').click();
      const select=manual.querySelector('select');
      select.selectedIndex=1;
      select.dispatchEvent(new Event('change'));
      const offer=document.querySelector('#W123 .variant-B');
      offer.querySelector('.primary').click();
      const restore=document.querySelector('#W123 .variant-C');
      restore.querySelector('button').click();
      const state=el=>el.querySelector('[role=status]').textContent;
      const ok=shown && test.getAttribute('aria-pressed')==='true'
        && state(manual).includes('Studio headset') && state(offer).includes('Studio headset')
        && state(restore).includes('Desk speakers') && [manual,offer,restore].every(el=>state(el).includes('Mic off'));
      $('reset').click();
      const stay=document.querySelector('#W123 .variant-B');
      stay.querySelector('button').click();
      return ok && state(stay).includes('Desk speakers') && state(stay).includes('Mic off')
        && document.querySelectorAll('.info[aria-expanded=true]').length===0;
    })()`),true);
    console.log('PASS',width,layout,scale);
  }
} finally { await page.close(); }
