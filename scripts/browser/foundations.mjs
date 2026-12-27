// Offline comparison only. No account, microphone or playback needed.
import assert from 'node:assert/strict';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { launchBrowser } from './cdp.mjs';

const decisions = [
  'W121B','W122B','W123C','W124A','W125B','W126B','W127B','W128B','W129A',
  'W130B','W131B','W132B','W133B','W134B','W135C','W136B','W137B','W138B',
  'W139B','W140A','W141B','W142C','W143C','W144B'
];
const spec = await readFile(new URL('../../docs/design-system/decisions.md', import.meta.url), 'utf8');
for (const choice of decisions) {
  const id = choice.slice(0,-1);
  const entries = spec.split('\n').filter(line => line.includes('</a>**'+id+' · '));
  assert.equal(entries.length,1,id+' should have one decision');
  assert.ok(entries[0].includes('Option '+choice.at(-1)+' · Selected'),id+' selection');
  assert.ok(entries[0].includes('(quickfire/foundations.html#'+id+')'),id+' comparison link');
}
const variants = decisions.flatMap(choice => ['A','B','C'].map(letter => choice.slice(0,-1)+letter));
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
            clipped:[...el.querySelectorAll('.card,.row,.ctl,.btn,.seg2,.join-prompt,.route,.join-actions,.stream-sheet,.sharing-menu,.stream-toast,.share-switch,.share-demo button,.share-demo footer')].some(n=>n.scrollWidth>n.clientWidth+1),
            phoneSmall:[...el.querySelectorAll('.btn,select,.join-demo button,.remember,.share-demo button,.share-demo label')].some(n=>!n.closest('[hidden]') && (n.offsetHeight<44||n.offsetWidth<44)),
            hiddenNote:[...el.querySelectorAll('.join-note')].some(n=>n.textContent &&
              (!n.checkVisibility({opacityProperty:true,visibilityProperty:true}) || !n.offsetHeight)),
            caption:el.querySelector('.caption').offsetHeight };
        });
      })()`);
      assert.deepEqual(frames.map(frame=>frame.id),variants);
      assert.deepEqual(await read(`[...document.querySelectorAll('.picked')].map(b=>{
        const a=b.closest('article');
        return a.parentElement.id+a.dataset.option;
      })`),decisions);
      assert.ok(await read('document.documentElement.scrollHeight >= document.querySelector("main").offsetHeight'));
      if (layout!=='phone') {
        const sizes=await read(`[...document.querySelectorAll('#W122 .sel')].map(el=>el.offsetWidth)`);
        assert.deepEqual(sizes,[220,220,256,256,292,292]);
      }
      for(const {id,x,y,width:w,height,clipped,phoneSmall,hiddenNote,caption} of frames) {
        if (out && theme==='dark' && scale===1) {
          const clip={x,y,width:w,height,scale:1};
          const {data}=await page.send('Page.captureScreenshot',{format:'png',clip,captureBeyondViewport:true});
          await writeFile(out+'/'+id+'-'+width+'.png',Buffer.from(data,'base64'));
        }
        assert.equal(clipped,false,id+' overflow at '+width);
        assert.equal(hiddenNote,false,id+' hidden information at '+width);
        assert.equal(caption,layout==='windows'?52:0);
        if (layout==='phone') assert.equal(phoneSmall,false,id+' touch size at '+width);
      }
    }
    assert.equal(await read(`(()=>{
      const info=document.querySelector('#W121 .info');
      info.focus();info.click();
      const shown=!$(info.getAttribute('aria-controls')).hidden && document.activeElement===info;
      const test=document.querySelector('#W122 .variant-B .sample-test');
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
    assert.equal(await read(`(()=>{
      const row=(n,letter)=>document.querySelector('#W'+n+' .variant-'+letter);
      const press=(el,id)=>el.querySelector('[data-action='+id+']').click();
      const status=el=>el.querySelector('[role=status]').textContent;
      const inline=row(124,'A'), prompt=row(124,'B'), saved=row(124,'C');
      if(inline.querySelector('input').checked || saved.querySelector('input').checked) return false;
      inline.querySelector('input').click();
      press(prompt,'remember');
      press(saved,'save');
      if(document.activeElement!==saved.querySelector('input')) return false;
      saved.querySelector('input').click();
      if(![inline,prompt,saved].every(el=>status(el).includes('Restore on'))) return false;
      for (const [i,letter] of ['A','B','C'].entries()) {
        const scope=row(125,letter);
        if(scope.querySelectorAll('.buttons strong').length!==i) return false;
        press(scope,'show');
        if(scope.querySelector('.details').hidden) return false;
      }
      const pick=row(126,'A'), offer=row(126,'B'), fallback=row(126,'C');
      press(pick,'choose');
      const output=pick.querySelector('select');
      output.selectedIndex=2;
      output.dispatchEvent(new Event('change'));
      press(offer,'speakers');
      press(fallback,'silence');
      const ok=status(pick).includes('USB headphones') && status(offer).includes('Desk speakers')
        && status(fallback).includes('Playback paused') && [pick,offer,fallback].every(el=>status(el).includes('Mic off'));
      $('reset').click();
      return ok && !document.querySelector('.setup input:checked');
    })()`),true);
    assert.equal(await read(`(()=>{
      const row=(n,letter)=>document.querySelector('#W'+n+' .variant-'+letter);
      const press=(el,id)=>el.querySelector('[data-action='+id+']').click();
      const status=el=>el.querySelector('[role=status]').textContent;
      const pick=row(127,'A'), named=row(127,'B'), test=row(127,'C');
      if(![pick,named,test].every(el=>status(el).includes('Mic off'))) return false;
      press(pick,'input');
      const input=pick.querySelector('select');
      if(document.activeElement!==input) return false;
      input.selectedIndex=2;
      input.dispatchEvent(new Event('change'));
      if(!status(pick).includes('Mic off')) return false;
      press(pick,'start');
      press(named,'start');
      press(test,'test');
      if(!status(pick).includes('USB mic') || !status(named).includes('Desk mic') ||
        !status(test).includes('Test finished') || status(test).includes('Mic on')) return false;
      press(test,'start');
      if(![pick,named,test].every(el=>status(el).includes('Mic on'))) return false;
      const wait=row(128,'A'), restored=row(128,'B'), ask=row(128,'C');
      press(restored,'revert');
      press(ask,'switch');
      if(!status(restored).includes('Desk speakers') || !status(ask).includes('Studio headphones') ||
        ![wait,restored,ask].every(el=>status(el).includes('Mic off'))) return false;
      const auto=row(129,'A'), manual=row(129,'B'), prompt=row(129,'C');
      press(auto,'undo');
      press(manual,'saveChange');
      press(prompt,'once');
      const ok=status(auto).includes('Standard') && status(manual).includes('Saved') &&
        status(prompt).includes('Standard next time');
      $('reset').click();
      return ok && status(row(127,'B')).includes('Mic off') &&
        status(row(128,'B')).includes('restored') && status(row(129,'A')).includes('Strong');
    })()`),true);
    assert.equal(await read(`(()=>{
      const row=(n,letter)=>document.querySelector('#W'+n+' .variant-'+letter);
      const press=(el,id)=>el.querySelector('[data-action='+id+']').click();
      const status=el=>el.querySelector('[role=status]').textContent;
      for (const letter of 'ABC') {
        const pair=row(130,letter);
        if(letter==='A') press(pair,'outputs');
        if(letter!=='C') press(pair,'useStudio');
        if(!status(pair).includes('Studio headset') || !status(pair).includes('Mic off')) return false;
        press(pair,'keepDesk');
        if(!status(pair).includes('Desk headset') || !status(pair).includes('Mic off')) return false;
        const match=row(131,letter);
        press(match,{A:'newSetup',B:'replace',C:'copy'}[letter]);
        if(!status(match).includes('Mic off') || !status(match).includes({A:'Standard',B:'linked',C:'Strong'}[letter])) return false;
        const saved=row(132,letter);
        if(letter==='B') {
          press(saved,'show');
          if(saved.querySelector('.details').hidden) return false;
          if([...saved.querySelectorAll('.row')].some(n=>n.scrollWidth>n.clientWidth+1)) return false;
          if(document.body.dataset.layout==='phone' &&
             [...saved.querySelectorAll('button')].some(n=>n.offsetHeight<44||n.offsetWidth<44)) return false;
        }
        const picker=saved.querySelector('select');
        if(picker) {
          picker.selectedIndex=1;
          picker.dispatchEvent(new Event('change'));
        }
        const forget=saved.querySelector('[aria-label="Forget Travel earbuds"]');
        forget.click();
        if(!saved.textContent.includes('Travel earbuds forgotten') ||
           document.activeElement.dataset.action!=='recover') return false;
        press(saved,'recover');
        if(document.activeElement!==forget || (picker && picker.value!=='Travel earbuds')) return false;
      }
      $('reset').click();
      return row(132,'B').querySelector('.details').hidden && row(132,'C').querySelector('select').selectedIndex===0;
    })()`),true);
    assert.equal(await read(`(()=>{
      const demo=(n,letter)=>document.querySelector('#W'+n+' .variant-'+letter);
      const press=(el,id)=>el.querySelector('[data-action='+id+']').click();
      const status=el=>el.querySelector('[role=status]').textContent;
      for (const letter of 'ABC') {
        const prompt=demo(133,letter);
        const output=prompt.querySelector('select');
        if(output) output.selectedIndex=1;
        prompt.querySelectorAll('[role=radio]')[1].click();
        prompt.querySelector('input').click();
        press(prompt,'check');
        if(prompt.querySelector('[role=radio]') || !prompt.textContent.includes('Listen only')) return false;
        const [mic,route]=prompt.querySelectorAll('select');
        if(route.value!==(output?'Desk speakers':'Studio headphones')) return false;
        mic.selectedIndex=route.selectedIndex=1;
        document.activeElement.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
        if(document.activeElement.dataset.action!=='join' || !prompt.querySelector('input').checked) return false;
        if(prompt.querySelector('[data-input]').textContent!=='Desk mic') return false;
        if(letter==='B' && prompt.querySelector('[data-output]').textContent!=='Desk speakers') return false;
        press(prompt,'check');
        if(![...prompt.querySelectorAll('select')].every(field=>field.selectedIndex===1)) return false;
        press(prompt,'done');
        press(prompt,'join');
        if(!status(prompt).includes('Mic off')) return false;
        const check=demo(134,letter);
        for(const field of check.querySelectorAll('select')) {
          field.selectedIndex=1;
          field.dispatchEvent(new Event('change'));
        }
        for(const test of check.querySelectorAll('[data-action=test]')) {
          test.click();
          if(!status(check).includes(letter==='A'?'Studio':'Desk') || !status(check).includes('Mic off')) return false;
        }
        press(check,'done');
        if(!status(check).includes('Mic off')) return false;
        const lost=demo(135,letter);
        if(!status(lost).includes('Mic off')) return false;
        if(letter==='C') {
          press(lost,'desk');
          if(!status(lost).includes('Desk mic on')) return false;
        } else {
          press(lost,'pick');
          if(!status(lost).includes('Mic off') || document.activeElement!==lost.querySelector('select')) return false;
          lost.querySelector('select').selectedIndex=1;
          press(lost,'enable');
          if(!status(lost).includes('USB mic on')) return false;
        }
      }
      $('reset').click();
      return demo(133,'C').querySelector('select').selectedIndex===0;
    })()`),true);
    assert.equal(await read(`(()=>{
      const demo=(n,letter)=>document.querySelector('#W'+n+' .variant-'+letter);
      const press=(el,id)=>el.querySelector('[data-action='+id+']').click();
      const status=el=>el.querySelector('[role=status]').textContent;
      for (const letter of 'ABC') {
        const keep=demo(136,letter);
        const toggle=keep.querySelector('input');
        if(toggle) {
          if(toggle.checked) return false;
          toggle.click();
        }
        press(keep,'done');
        if(!status(keep).includes('Mic off') || document.activeElement.dataset.action!=='join') return false;
        press(keep,'join');
        if(letter==='A') {
          if(!status(keep).includes('This call only')) return false;
        } else {
          if(!status(keep).includes('Defaults saved')) return false;
          press(keep,'undo');
          if(!status(keep).includes('Call unchanged')) return false;
        }
        const pair=demo(137,letter);
        if(letter==='A') press(pair,'picker');
        press(pair,letter==='C'?'desk':'studio');
        if(!status(pair).includes(letter==='C'?'Desk mic':'Studio mic') || !status(pair).includes('Mic off')) return false;
        const live=demo(138,letter);
        if(!status(live).includes('Lounge can hear you')) return false;
        if(letter==='C') press(live,'mute');
        press(live,letter==='A'?'testLive':'muteTest');
        const state=letter==='A'?'Lounge can hear you':'Muted in Lounge';
        if(!status(live).includes(state)) return false;
        press(live,letter==='A'?'stopLive':'stop');
        if(!status(live).includes(state)) return false;
      }
      $('reset').click();
      const change=demo(136,'B');
      press(change,'done');
      press(change,'cancel');
      return status(change).includes('Defaults unchanged');
    })()`),true);
    assert.equal(await read(`(()=>{
      const demo=(n,letter)=>document.querySelector('#W'+n+' .variant-'+letter);
      const press=(el,id)=>el.querySelector('[data-action='+id+']').click();
      for (const letter of 'ABC') {
        const presets=demo(139,letter);
        for(const button of presets.querySelectorAll('[data-tier]')) {
          button.click();
          if(presets.querySelectorAll('[aria-pressed=true]').length!==1 ||
             button.getAttribute('aria-pressed')!=='true') return false;
        }
        const share=demo(140,letter);
        const source=share.querySelector('select');
        const submit=share.querySelector('.submit');
        if(!share.innerText.includes('notifications except Noise') || submit.disabled!==(letter==='C')) return false;
        if(letter==='C') share.querySelector('input').click();
        if(submit.disabled) return false;
        source.selectedIndex=0;
        source.dispatchEvent(new Event('change'));
        if(submit.disabled || submit.textContent.includes('PC audio') || !share.innerText.includes('Video only')) return false;
        source.selectedIndex=2;
        source.dispatchEvent(new Event('change'));
        if(submit.disabled!==(letter==='C') || submit.textContent.includes('PC audio')!==(letter==='B')) return false;
        share.querySelector('.cancel').click();
        if(!share.innerText.includes('Nothing shared')) return false;
        const menu=demo(141,letter);
        if(letter==='A') {
          press(menu,'audio');
          menu.querySelector('select').selectedIndex=0;
          press(menu,'apply');
        } else press(menu,'mute');
        if(!menu.innerText.includes('Off')) return false;
        if(letter!=='A') {
          if(document.activeElement.dataset.action!=='mute') return false;
          press(menu,'mute');
          if(!menu.innerText.includes('Shared app only')) return false;
        }
        press(menu,'audio');
        menu.querySelector('select').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
        if(document.activeElement.dataset.action!=='audio') return false;
      }
      $('reset').click();
      return demo(140,'C').querySelector('.submit').disabled;
    })()`),true);
    assert.equal(await read(`(()=>{
      const demo=(n,letter)=>document.querySelector('#W'+n+' .variant-'+letter);
      const press=(el,id)=>el.querySelector('[data-action='+id+']').click();
      for (const letter of 'ABC') {
        const game=demo(142,letter), pc=demo(143,letter), missing=demo(144,letter);
        if(!/muted/i.test(game.innerText)||!pc.innerText.includes('Muted')) return false;
        if(letter==='A') {
          for(const el of [game,pc]) {
            press(el,'review');
            el.querySelector('select').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
            if(document.activeElement.dataset.action!=='review' || !el.innerText.includes('Muted')) return false;
            press(el,'review');
          }
          if(!pc.innerText.includes('notifications except Noise')) return false;
          press(pc,'apply');
          press(game,'apply');
        } else {
          if(!pc.innerText.includes('notifications except Noise')) return false;
          press(pc,'pc');
          press(game,'game');
        }
        if(!pc.innerText.includes('notifications except Noise') || !game.innerText.includes('Orbit Rally only')) return false;
        if(!missing.innerText.includes('Sharing video only')) return false;
        press(missing,letter==='B'?'dismiss':'source');
        if(!missing.innerText.includes(letter==='B'?'Sound off':'browser picker')) return false;
      }
      $('reset').click();
      press(demo(142,'C'),'dismiss');
      press(demo(143,'C'),'game');
      press(demo(144,'B'),'source');
      const ok=demo(142,'C').innerText.includes('Sound off') && demo(143,'C').innerText.includes('Orbit Rally only')
        && demo(144,'B').innerText.includes('browser picker');
      $('reset').click();
      return ok;
    })()`),true);
    console.log('PASS',width,layout,scale);
  }
} finally { await page.close(); }
