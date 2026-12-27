// Standalone library, with the same stylesheets as the live client. No host or login.
import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import { launchBrowser } from './cdp.mjs';

const page = await launchBrowser({ label: 'design', disableGpu: true });
// Some of the geometry sweeps exercise hundreds of layouts in one call.
const read = code => page.evaluate(code, { timeoutMs: 180000 });
const resize = async width => {
  await page.send('Emulation.setDeviceMetricsOverride', {
    width, height: 1100, deviceScaleFactor: 1, mobile: false,
  });
  // Let the resize handler apply the phone layout before reading transition targets.
  await read('new Promise(resolve => requestAnimationFrame(() => resolve(true)))');
  await settle();
};
// Chromium can leave a captured transition's .finished promise pending
// after its playState reaches "finished". Check the live set each frame,
// including replacements, and keep the normal evaluation timeout.
const settle = () => read(`(async () => {
  while (document.getAnimations().some(a => a instanceof CSSTransition &&
    (a.pending || !['finished', 'idle'].includes(a.playState)))) {
    await new Promise(resolve => requestAnimationFrame(resolve));
  }
  return true;
})()`);
const out = process.env.NOISE_DESIGN_SHOTS;
async function capture(name) {
  if (!out) return;
  await mkdir(out, { recursive: true });
  // Avoid capturing a blend of the previous theme and the new one.
  await settle();
  const { data } = await page.send('Page.captureScreenshot', { format: 'png' });
  await writeFile(out + '/' + name + '.png', Buffer.from(data, 'base64'));
}

async function checkLibrary() {
  await resize(728);
  // The full library renders the comparison frames, including native picker examples.
  await page.navigate(new URL('../../docs/design-system/index.html', import.meta.url).href, 60000);
  await read('document.fonts.ready.then(() => true)');
  const themes = await read('[...document.querySelector("#theme").options].map(o=>o.value)');
  assert.equal(themes.length, 9);
  // Split slow runs with NOISE_DESIGN_PART=<theme> and then "components".
  // The latter starts at the same final width, theme and density as a full run.
  const part = process.env.NOISE_DESIGN_PART;
  const components = part === 'components';
  if (part && !components) assert.ok(themes.includes(part), 'Unknown theme ' + part);
  const widths = [320, 390, 667, 728, 1240];
  const selected = !part ? themes : components ? themes.slice(-1) : [part];
  for (const width of components ? widths.slice(-1) : widths) {
    await resize(width);
    for (const theme of selected) {
      for (const size of ['standard', 'roomy']) {
        await read(`(() => {
          for (const [id, value] of [['theme','${theme}'], ['density','${size}']]) {
            const select = document.getElementById(id);
            select.value = value;
            select.dispatchEvent(new Event('change'));
          }
        })()`);
        await settle();
        const metrics = await read(`(() => {
          const [a,b] = [...document.querySelectorAll('.join-actions > button')];
          const style = getComputedStyle(b);
          const box = b.getBoundingClientRect(), left = a.getBoundingClientRect();
          const mic = document.querySelector('.mic-test-toggle').getBoundingClientRect();
          const field = document.querySelector('.sel select').getBoundingClientRect();
          return [box.height, box.left - left.right, left.top - box.top, mic.height, field.height,
            parseFloat(style.paddingLeft), parseFloat(style.borderRadius),
            document.documentElement.scrollWidth <= innerWidth && document.body.scrollWidth <= innerWidth &&
            [...document.querySelectorAll('button, .sample-area, .join-prompt, .join-actions, .tools')].every(e => {
              // A fixed-size demo can be wider than the phone displaying the library.
              // Require an explicit local scroller. Only the hit area of a quality
              // chip may overhang its face, never its text.
              if (e.getBoundingClientRect().right > innerWidth) {
                let clip = e.parentElement;
                while (clip && clip !== document.body) {
                  if (clip.scrollWidth > clip.clientWidth && ['scroll','auto'].includes(getComputedStyle(clip).overflowX)) break;
                  clip = clip.parentElement;
                }
                if (!clip || clip === document.body) throw Error('Outside frame ' + e.outerHTML.slice(0,160));
              }
              // W241: the invite card's picture button carries its pencil badge
              // over the corner; that badge has no text either.
              const badge = e.matches('.invc .face') ? e.querySelector('.pencil') : null;
              const overhang = e.matches('.wo-top button') ? Math.max(0, -parseFloat(getComputedStyle(e,'::after').right) || 0)
                : badge ? Math.max(0, -parseFloat(getComputedStyle(badge).right) || 0) : 0;
              if (e.scrollWidth > e.clientWidth + overhang + 1) throw Error('Content overflow ' + e.scrollWidth + '/' + e.clientWidth + ' ' + e.outerHTML.slice(0,180));
              return true;
            })];
        })()`);
        const roomy = size === 'roomy';
        const height = width < 700 ? 44 : roomy ? 32 : 28;
        assert.deepEqual(metrics, [height, roomy ? 12 : 8, 0, height, width < 700 ? 44 : 32,
          roomy ? 14 : 12, 8, true], JSON.stringify({ width, theme, size, metrics }));
        if (width === 728 && ['dark','paper'].includes(theme)) await capture(theme + '-' + size);
      }
    }
  }
  if (part && !components) {
    console.log('PASS library · ' + part + ' × 5 widths × 2 densities');
    return;
  }
  for (const width of [320, 390, 1240]) {
    await resize(width);
    for (const marker of ['A', 'B', 'C']) {
      const state = await read(`(() => {
        const select = document.querySelector('#voice-marker');
        select.value = '${marker}';
        select.dispatchEvent(new Event('change'));
        const card = document.querySelector('#demo .join-prompt');
        const rows = [...card.querySelectorAll('[role=radio]')];
        const edges = new Set(rows.filter(row=>!row.hidden).map(row=>row.querySelector('.ot').getBoundingClientRect().left));
        rows[1].click();
        const result = [card.dataset.marker, edges.size, rows.every(row=>row.scrollWidth<=row.clientWidth+1),
          rows.map(row=>row.ariaChecked), card.querySelector('.btn-accent').textContent];
        rows[0].click();
        return result;
      })()`);
      assert.deepEqual(state,[marker,1,true,['false','true','false'],'Listen only']);
    }
  }
  await read(`document.querySelector('#voice-marker').value='B';document.querySelector('#voice-marker').dispatchEvent(new Event('change'))`);
  for (const width of [320, 1240]) {
    await resize(width);
    for (const variant of ['A','B','C']) for (const source of ['mic','listen','saved-mic','saved-listen']) {
      const start = source.endsWith('listen') ? 1 : 0;
      const tag = variant === 'A' ? 'default' : variant === 'B' && source.startsWith('saved-') ? 'Saved for this room on this device' : null;
      const result = await read(`(() => {
        const card = document.querySelector('#demo .join-prompt');
        const rows = [...card.querySelectorAll('[role=radio]')];
        for (const [id,value] of [['voice-tag','${variant}'],['voice-start','${source}']]) {
          const el = document.getElementById(id);
          el.value = value;
          el.dispatchEvent(new Event('change'));
        }
        const state = () => [rows.findIndex(r=>r.ariaChecked==='true'), rows.findIndex(r=>r.querySelector('.tag')),
          card.querySelector('.tag')?.textContent ?? null, rows.every(r=>r.scrollWidth<=r.clientWidth+1)];
        const first = state();
        rows[${1-start}].click();
        card.querySelector('.remember:not([hidden]) input,.next-join input').click();
        const changed = state();
        card.querySelector('.join-actions > .ghost').click();
        return [first,changed,state(),!!card.querySelector('.join-actions input:checked')];
      })()`);
      const expected = [start,tag ? start : -1,tag,true];
      assert.deepEqual(result,[expected,[1-start,...expected.slice(1)],expected,false]);
    }
  }
  await read(`for (const id of ['voice-tag','voice-start']) {
    const el = document.getElementById(id);
    el.selectedIndex = id === 'voice-tag' ? 1 : 0;
    el.dispatchEvent(new Event('change'));
  }`);
  for (const width of [320, 390, 1240]) {
    await resize(width);
    for (const variant of ['A','B','C']) {
      const state = await read(`(() => {
        const set = (id,value) => {
          const el = document.getElementById(id);
          el.value = value;
          el.dispatchEvent(new Event('change'));
        };
        set('voice-memory','${variant}');
        set('voice-start','saved-listen');
        const card = document.querySelector('#demo .join-prompt');
        const rows = card.querySelectorAll('[role=radio]');
        const action = () => {
          card.querySelector('.btn-accent').click();
          return document.getElementById('metrics').textContent.split(' · ').at(-1);
        };
        rows[0].click();
        const keep = action();
        const menu = card.querySelector('.next-join select');
        const forget = card.querySelector('.forget-choice');
        if (menu) menu.value = 'save';
        else card.querySelector('.remember:not([hidden]) input,.next-join input').click();
        const replace = action();
        if (menu) menu.value = 'clear';
        if (forget) forget.click();
        const clear = action();
        const intact = rows[0].ariaChecked === 'true' && !!rows[1].querySelector('.tag');
        if (forget) forget.click();
        const undo = action();
        card.querySelector('.join-actions > .ghost').click();
        const cancel = action();
        card.querySelector('.device-action').click();
        card.querySelector('.device-preview button:last-child').click();
        const check = action();
        set('voice-start','mic');
        card.querySelector('.remember input').click();
        const first = action();
        set('voice-memory','C');
        return [keep,replace,clear,intact,undo,cancel,check,first];
      })()`);
      const afterClear = variant === 'A' ? 'Join with microphone' : 'Use general setting';
      assert.deepEqual(state, ['Listen only','Join with microphone',afterClear,true,
        variant === 'C' ? 'Join with microphone' : afterClear,'Listen only','Listen only','Join with microphone']);
    }
  }
  for (const width of [320, 1240]) {
    await resize(width);
    const outcomes = await read(`(() => {
      const set = (key,value) => {
        const el = document.getElementById('entry-' + key);
        el.value = value;
        el.dispatchEvent(new Event('change'));
      };
      const outcome = () => document.getElementById('entry-result').textContent;
      const states = [];
      set('state','idle');
      set('general','mic');
      for (const variant of ['A','B','C']) {
        set('variant',variant);
        for (const saved of ['listen','mic','']) {
          set('saved',saved);
          states.push(outcome().split(' ')[0]);
        }
      }
      set('general','setup');
      states.push(outcome().includes('Join with mic has focus. Check devices is optional.'));
      set('saved','mic');
      states.push(outcome().startsWith('Ask'));
      set('state','switch');
      states.push(outcome().startsWith('Confirm'));
      return states;
    })()`);
    assert.deepEqual(outcomes, ['Ask','Ask','Ask','Join','Ask','Ask','Join','Join','Ask',true,true,true]);
  }
  for (const width of [320, 1240]) {
    await resize(width);
    for (const variant of ['A','B','C']) for (const pending of ['save','forget']) {
      const state = await read(`(() => {
        const card = document.querySelector('#demo .join-prompt');
        const set = (id,value) => {
          const el = document.getElementById(id);
          el.value = value;
          el.dispatchEvent(new Event('change'));
        };
        set('voice-start','saved-mic');
        set('voice-check','${variant}');
        const radios = [...card.querySelectorAll('[role=radio]:not([hidden])')];
        radios[1].click();
        card.querySelector('${pending === 'save' ? '.next-join input' : '.forget-choice'}').click();
        if (radios.length === 3) {
          radios[2].click();
          card.querySelector('.join-actions > .btn-accent').click();
        } else card.querySelector('.device-action').click();
        return [radios.length, document.activeElement.textContent, card.querySelector('.join-actions').hidden,
          card.querySelector('.device-preview p').textContent, !!card.querySelector('.tag')];
      })()`);
      assert.deepEqual(state,[variant==='A'?3:2,'Test microphone',true,'Selected mode · Listen only',true]);
      if (pending === 'save') {
        await page.send('Input.dispatchKeyEvent', {type:'keyDown',key:'Escape',windowsVirtualKeyCode:27});
      } else {
        await read("document.querySelector('.device-preview button:last-child').click()");
      }
      assert.deepEqual(await read(`(() => {
        const card = document.querySelector('#demo .join-prompt');
        return [document.activeElement===card.querySelector('.join-actions > .btn-accent'),
          card.querySelectorAll('[role=radio]')[1].ariaChecked, card.querySelector('.forget-choice').textContent,
          !!card.querySelector('.next-join input:checked'), !card.querySelector('.device-preview')];
      })()`),[true,'true',pending==='save'?'Forget':'Undo',pending==='save',true]);
    }
  }
  // V06. Use real key events so the browser invokes the focused control.
  const setupKey = async (key,code) => {
    for (const type of ['keyDown','keyUp']) {
      await page.send('Input.dispatchKeyEvent',{type,key,windowsVirtualKeyCode:code,
        text:key==='Enter'&&type==='keyDown'?'\r':''});
    }
  };
  for (const width of [320,1240]) {
    await resize(width);
    for (const variant of ['A','B','C']) {
      const state = await read(`(() => {
        document.querySelector('#voice-setup').value = '${variant}';
        document.querySelector('#try-setup').click();
        const card = document.querySelector('#demo .join-prompt');
        return [document.activeElement.matches('.btn-accent,.device-action,h4') &&
          (document.activeElement.closest('.device-preview') ? 'panel' :
          document.activeElement.matches('.device-action') ? 'check' : 'join'),
          !!card.querySelector('.check-cue'),card.querySelectorAll('[role=radio]:not([hidden])').length,
          !!card.querySelector('.tag'),card.scrollWidth<=card.clientWidth];
      })()`);
      assert.deepEqual(state,[{A:'join',B:'check',C:'panel'}[variant],variant==='B',2,false,true]);
      await setupKey('Enter',13);
      if (variant === 'A') {
        assert.match(await read("document.querySelector('#metrics').textContent"),/^Preview · Join with mic/);
        await setupKey('3',51);
      }
      assert.deepEqual(await read(`[document.querySelector('#demo .join-actions').hidden,
        document.querySelector('.device-preview p').textContent,
        document.activeElement.tagName,!!document.querySelector('.check-cue')]`),
        [true,'Selected mode · Join with microphone',variant==='C'?'H4':'BUTTON',false]);
      await setupKey('Escape',27);
      assert.equal(await read("document.activeElement.matches('#demo .join-actions > .btn-accent')"),true);
      for (const key of ['2','1']) {
        await setupKey(key,key.charCodeAt(0));
        assert.equal(await read("document.activeElement.matches('[role=radio][aria-checked=true]')"),true);
      }
    }
  }
  await read(`document.querySelector('#demo .join-actions > .ghost').click()`);
  // W240. A and both earlier layouts keep the setting and show its correct home.
  for (const trial of ['before', 'B', 'A']) {
    assert.deepEqual(await read(`(() => {
      const layout = document.querySelector('#example-layout');
      layout.value = '${trial}';
      layout.dispatchEvent(new Event('change'));
      document.querySelector('#example-find-rate').click();
      const fold = document.querySelector('#example-advanced');
      return [document.querySelectorAll('#example-pages li').length, fold.open,
        fold.querySelector('small').textContent, document.activeElement.id];
    })()`), trial === 'A' ? [11,true,'2 settings','example-rate'] : [18,false,'1 setting','example-rate']);
  }
  assert.deepEqual(await read(`[document.querySelector('#preference-trial').value,
    document.querySelectorAll('#join-mode label small').length,
    document.querySelector('#join-mode [value=setup]').getAttribute('aria-label')]`),
    ['C',3,'Ask before using mic']);
  // V07 shares the same stored values and keyboard order across all three layouts.
  for (const width of [320,390,820,1240]) {
    await resize(width);
    for (const choice of ['A','B','C']) {
      await read(`(() => {
        const select = document.querySelector('#preference-trial');
        select.value = '${choice}';
        select.dispatchEvent(new Event('change'));
        document.querySelector('#join-mode input:checked').focus();
      })()`);
      const positions = [];
      for (const value of ['setup','mic','listen','setup']) {
        const snapshot = await read(`(() => {
          const row = document.querySelector('[data-row=joinmode]');
          const group = row.querySelector('[role=radiogroup]');
          const picked = group.querySelector('input:checked');
          const note = row.querySelector('.mode-note');
          const visible = note ? [...note.children].filter(el=>getComputedStyle(el).visibility==='visible') :
            [document.getElementById(picked.getAttribute('aria-describedby'))];
          return [picked.value,picked===document.activeElement,visible.map(v=>v.dataset.mode),
            row.scrollWidth<=row.clientWidth+1 && group.scrollWidth<=group.clientWidth+1,
            [...group.querySelectorAll('label')].every(l=>l.offsetHeight>=(innerWidth<700?44:28)),
            [row.offsetHeight,group.offsetTop-row.offsetTop]];
        })()`);
        positions.push(snapshot.pop().join('/'));
        assert.deepEqual(snapshot,[value,true,[value],true,true],JSON.stringify({width,choice,value,snapshot}));
        if (positions.length < 4) await setupKey('ArrowRight',39);
      }
      assert.equal(new Set(positions).size,1);
    }
  }
  // V08. Moving the preference keeps the same selected radio and its description.
  for (const width of [320,390,820,1240]) {
    await resize(width);
    for (const option of ['A','B','C']) {
      const state = await read(`(() => {
        const row = document.querySelector('[data-row=joinmode]');
        const select = document.getElementById('placement-trial');
        const more = document.getElementById('more-voice');
        const saved = row.querySelector('input:checked');
        select.value = '${option}';
        select.dispatchEvent(new Event('change'));
        const hidden = row.offsetWidth===0;
        if (hidden) more.click();
        const group = row.querySelector('[role=radiogroup]');
        const visible = group.offsetWidth>0 && group.scrollWidth<=group.clientWidth+1;
        const next = row.closest('.card').nextElementSibling?.id || '';
        const intact = saved===row.querySelector('input:checked') && group.getAttribute('aria-describedby').includes('scope-media')
          && [...group.querySelectorAll('input')].every(input=>document.getElementById(input.getAttribute('aria-describedby'))?.offsetWidth);
        if (hidden) more.click();
        return [hidden,visible,next,intact,more.getAttribute('aria-expanded')];
      })()`);
      assert.deepEqual(state,[option==='A',true,{A:'advanced-demo',B:'prefs-advanced',C:'prefs-microphone'}[option],true,'false']);
    }
  }
  // V09 counts available rows, including a disabled Windows-only setting.
  for (const width of [320,390,820,1240]) {
    await resize(width);
    for (const choice of ['A','B','C']) {
      const state = await read(`(() => {
        const set = (key,value) => {
          const el = document.getElementById('advanced-'+key);
          el.value = value;
          el.dispatchEvent(new Event('change'));
        };
        set('preview','no');
        set('trial','${choice}');
        const host = document.querySelector('[data-advanced]');
        const button = host.querySelector('.audio-toggle');
        const count = () => button?.querySelector('small').textContent || '';
        const before = count();
        const initial = host.querySelectorAll('.row').length;
        const available = !!host.querySelector('[data-row=previews]')?.offsetWidth;
        set('preview','yes');
        button?.focus();
        return [before,count(),initial,available,button?.offsetHeight || 0,
          button?.getAttribute('aria-controls') || '', host.scrollWidth<=host.clientWidth+1];
      })()`);
      const split = choice==='A';
      assert.deepEqual(state,choice==='C'?['','',7,false,0,'',true]:
        [split?'5 settings':'7 settings',split?'6 settings':'8 settings',8,false,44,'advanced-options',true]);
      if (choice!=='C') {
        await setupKey('Enter',13);
        assert.deepEqual(await read(`[document.activeElement.ariaExpanded,
          !!document.querySelector('[data-row=previews]').offsetWidth]`),['true',true]);
        await setupKey(' ',32);
        assert.equal(await read("document.activeElement.ariaExpanded"),'false');
      }
      assert.deepEqual(await read(`(() => {
        document.querySelector('#find-volume').click();
        return [document.activeElement.id,!!document.querySelector('[data-row=previews]').offsetWidth,
          document.querySelector('[data-advanced]').scrollWidth<=document.querySelector('[data-advanced]').clientWidth+1];
      })()`),['voice-volume',true,true]);
    }
  }
  // V10 repositions existing sliders and only opens Advanced for an enclosed target.
  for (const width of [320,390,820,1240]) {
    await resize(width);
    await read(`window.sampleLevels = ['prefs-gain','voice-volume','soundboard-volume'].map((id,i)=>{
      const el = document.getElementById(id);
      el.value = [125,75,40][i];
      el.dispatchEvent(new Event('input',{bubbles:true}));
      return el;
    })`);
    for (const choice of ['A','B','C','A']) {
      for (const [i,key] of ['gain','voicevol','sbvol'].entries()) {
        const state = await read(`(() => {
          const el = document.getElementById('volume-trial');
          el.value = '${choice}';
          el.dispatchEvent(new Event('change'));
          const toggle = document.querySelector('.audio-toggle');
          const before = toggle.ariaExpanded;
          advancedDemo.find('${key}');
          const input = window.sampleLevels[${i}];
          return [before,toggle.ariaExpanded,toggle.querySelector('small').textContent,
            input===document.activeElement,input.closest('.row').parentElement.id,
            input.closest('label').querySelector('output').value,
            window.sampleLevels.every(s => s.isConnected && document.querySelectorAll('#'+s.id).length===1 &&
              s.getAttribute('aria-describedby').includes('scope-media') && !!document.getElementById(s.getAttribute('aria-labelledby')))];
        })()`);
        const promoted = choice==='C' || (choice==='B' && key==='voicevol');
        assert.deepEqual(state,['false',String(!promoted),({A:8,B:7,C:5})[choice]+' settings',true,
          promoted ? (i===0?'prefs-microphone':'prefs-playback') : 'advanced-options',['125%','75%','40%'][i],true]);
      }
    }
  }
  // V11 keeps the native slider and reserves the same space across scales.
  for (const width of [320,390,820,1240]) {
    await resize(width);
    for (const choice of ['A','B','C','B']) {
      const state = await read(`(() => {
        const el = document.getElementById('scale-trial');
        el.value = '${choice}';
        el.dispatchEvent(new Event('change'));
        return window.sampleLevels.map(input => {
          const field = input.closest('label');
          const scale = field.querySelector('.level-scale');
          const tick = scale?.querySelector('.mid')?.getBoundingClientRect();
          const box = input.getBoundingClientRect();
          return [input.isConnected && box.width>0, input.value, scale?.ariaHidden ?? '',
            [...(scale?.children ?? [])].map(mark => mark.textContent),
            !tick || Math.abs(tick.x+tick.width/2-box.x-box.width/2)<=0.5];
        });
      })()`);
      for (const [i,row] of state.entries()) {
        const marks = choice==='A' ? [] : choice==='B' ? (i===1?[]:['100%']) :
          (i===1?['0%','100%']:['0%','100%','200%']);
        assert.deepEqual(row,[true,['125','75','40'][i],marks.length?'true':'',marks,true]);
      }
    }
    await read("window.sampleLevels[0].focus()");
    for (const value of [95,100,105,125]) {
      await read(`window.sampleLevels[0].value = ${value-5}`);
      await setupKey('ArrowRight',39);
      assert.equal(await read("document.querySelector('#prefs-gain-value').value"), value+'%');
    }
  }
  // V12 compares separate cards. A change to the mic action must leave the selector still in B.
  for (const width of [320,390,700,820,1240]) {
    await resize(width);
    for (const choice of ['A','B','C']) {
      const state = await read(`(() => {
        const trial = document.getElementById('device-trial');
        trial.value = '${choice}';
        trial.dispatchEvent(new Event('change'));
        const rows = ['mic','out'].map(id=>document.querySelector('[data-row='+id+']'));
        const mic = rows[0].querySelector('button');
        const selector = rows[0].querySelector('select');
        selector.selectedIndex = 1;
        const before = selector.getBoundingClientRect().left;
        mic.click();
        const controls = rows.map(row=>[row.querySelector('.sel'),row.querySelector('button')]);
        const aligned = controls[0].every((el,i)=>{
          const a=el.getBoundingClientRect(),b=controls[1][i].getBoundingClientRect();
          return Math.abs(a.x-b.x)<=.5 && Math.abs(a.right-b.right)<=.5;
        });
        const still = Math.abs(before-selector.getBoundingClientRect().left)<=.5;
        mic.click();
        return [aligned,still,rows.every(row=>row.scrollWidth<=row.clientWidth+1),
          selector.selectedIndex,controls.flat().every(el=>el.offsetHeight>=${width<700?44:28})];
      })()`);
      if (choice!=='A') assert.deepEqual(state,[true,true,true,1,true],width+' '+choice+' '+state);
    }
  }
  // V13 compares an optional browser action. Keep the chosen device and the V12 test column.
  for (const width of [320,390,820,1240]) {
    await resize(width);
    for (const choice of ['A','B','C','off']) {
      const state = await read(`(() => {
        const trial = document.getElementById('picker-trial');
        const row = document.querySelector('[data-row=out]');
        const input = row.querySelector('select');
        input.selectedIndex = 1;
        trial.value = '${choice}';
        trial.dispatchEvent(new Event('change'));
        const action = document.getElementById('choose-output');
        if (!action.hidden) action.focus();
        const width = el => el.getBoundingClientRect().width;
        const list = [...row.querySelectorAll('select,button')].filter(el=>el.offsetWidth);
        return [action.hidden,action.hidden || action===document.activeElement,
          list.indexOf(action),row.scrollWidth<=row.clientWidth+1,
          Math.abs(width(row.querySelector('.sel'))-width(action))<.5,
          input.selectedIndex,action.hidden || action.offsetHeight>=${width<700?44:24}];
      })()`);
      assert.deepEqual(state,[choice==='off',true,choice==='off'?-1:choice==='C'?0:2,true,choice==='B',1,true]);
      if (choice!=='off') {
        await setupKey('Enter',13);
        assert.deepEqual(await read(`[document.activeElement.id,document.querySelector('[data-row=out] select').selectedIndex,
          document.getElementById('audio').textContent.includes('Preview only')]`),['choose-output',1,true]);
      }
    }
  }
  // V14 never opens a microphone. Sweep the reading across a fixed threshold.
  for (const width of [320,390,820,1240]) {
    await resize(width);
    for (const choice of ['A','B','C']) {
      const state = await read(`(() => {
        const trial = document.getElementById('threshold-trial');
        trial.value = '${choice}';
        trial.dispatchEvent(new Event('change'));
        const meter = document.querySelector('#prefs-meter');
        const row = meter.closest('.row');
        const sample = document.getElementById('level-trial');
        row.querySelector('input[value=auto]').click();
        const frames = ['-42','-38','-16',''].map(level=>{
          sample.value = level;
          sample.dispatchEvent(new Event('change'));
          return [row.offsetHeight, (row.querySelector('.threshold-note') || row.querySelector('.ml-thr')).getBoundingClientRect().x,
            row.querySelector('.ml-you').hidden, meter.ariaValueNow];
        });
        meter.focus();
        return [new Set(frames.map(f=>f[0])).size,new Set(frames.map(f=>f[1])).size,
          frames.map(f=>f[2]),frames.every(f=>f[3]==='-40'),meter.getAttribute('aria-labelledby')];
      })()`);
      assert.equal(state[0],1);
      if(choice!=='A')assert.equal(state[1],1);
      assert.deepEqual(state.slice(2),[[false,false,false,true],true,'sr-sens']);
      for (const [key,code,value] of [['Home',36,-60],['ArrowRight',39,-59],['PageUp',33,-54],['End',35,0]]) {
        await setupKey(key,code);
        assert.deepEqual(await read(`[document.activeElement.ariaValueNow,
          document.querySelector('#prefs-sens input:checked').value]`),[String(value),'manual']);
      }
    }
  }
  // V15. The live reading may move only in the follow-the-level trial.
  for (const width of [320,390,820,1240]) {
    await resize(width);
    for (const choice of ['A','B','C']) {
      const state = await read(`(() => {
        const change = (id,value) => {
          const el = document.getElementById(id);
          el.value = value;
          el.dispatchEvent(new Event('change'));
        };
        change('live-trial','${choice}');
        const meter = document.querySelector('#prefs-meter');
        const row = meter.closest('.row');
        row.querySelector('input[value=auto]').click();
        const frames = ['-60','-52','-38','-23','-3',''].map(level=>{
          change('level-trial',level);
          const reading = row.querySelector('.input-reading') || row.querySelector('.ml-you');
          return [row.offsetHeight,reading.getBoundingClientRect().x,
            row.querySelector('.threshold-note').getBoundingClientRect().x,
            reading.dataset.state||'',meter.ariaValueText.includes('your level'),
            !!reading.closest('[aria-hidden=true]')];
        });
        const stable = i => new Set(frames.map(f=>f[i])).size===1;
        meter.focus();
        return [stable(0),stable(1),stable(2),frames.map(f=>f[3]),frames.every((f,i)=>f[4]===(i<5)&&f[5]),
          document.getElementById('threshold-trial').value];
      })()`);
      assert.deepEqual(state,[true,choice!=='A',true,choice==='A'?Array(6).fill(''):
        ['below','below','above','above','above','idle'],true,'B']);
      await setupKey('ArrowRight',39);
      assert.deepEqual(await read(`[document.activeElement.ariaValueNow,
        document.querySelector('[data-row=sens]').dataset.livePosition]`),['-39',choice]);
    }
  }
  // V16 compares desktop dock contents with the W04 channel edges.
  await resize(1240);
  assert.equal(await read("document.getElementById('call-touch').value"),'B');
  assert.equal(await read("document.getElementById('status-touch').value"),'B');
  await read("document.getElementById('status-touch').value='A'");
  await read("document.getElementById('call-touch').value='A'"); // Original V16–V20 geometry.
  assert.equal(await read("document.querySelector('#dock-trial').value"),'C');
  for (const width of [200,232,264,380]) for (const trial of ['A','B','C']) {
    const edges = await read(`(() => {
      const sample = document.querySelector('#dock-sample');
      document.querySelector('#dock-width').value = '${width}';
      const select = document.querySelector('#dock-trial');
      select.value = '${trial}';
      select.dispatchEvent(new Event('change'));
      const rect = sample.getBoundingClientRect();
      return [rect.width, ...['.channel-icon','.channel-name','.bars','.vc-status','.vc-btns']
        .map(s => sample.querySelector(s).getBoundingClientRect().left - rect.left - sample.clientLeft)];
    })()`);
    const expected = trial === 'A' ? [19,45,19] : [16,40,16];
    assert.deepEqual(edges,[width,16,40,...expected],`V16 ${trial} at ${width}: ${edges}`);
  }
  // V17 compares the profile strip against V16 C, both in and out of a call.
  assert.equal(await read("document.getElementById('profile-touch').value"),'B');
  await read("document.getElementById('profile-touch').value='A'"); // Fine-pointer baseline through V21.
  assert.equal(await read("document.querySelector('#profile-trial').value"),'B');
  for (const width of [200,232,264,380]) for (const trial of ['A','B','C']) {
    const states = await read(`[false,true].map(active => {
      const el = id => document.getElementById(id);
      el('dock-width').value = '${width}';
      el('profile-trial').value = '${trial}';
      el('dock-active').checked = active;
      el('dock-active').dispatchEvent(new Event('change'));
      const strip = document.querySelector('#dock-sample .identity');
      const box = strip.getBoundingClientRect();
      const avatar = strip.querySelector('.self-avatar-wrap').getBoundingClientRect();
      const buttons = [...strip.querySelectorAll('.me-controls button')].map(b => b.getBoundingClientRect());
      return [el('voice-dock').offsetHeight > 0,box.width,box.height,avatar.x - box.x,
        box.right-buttons[2].right,buttons[1].left-buttons[0].right,
        buttons.every(b => b.width === 32 && b.height === 32 && b.y === avatar.y)];
    })`);
    const gap = {A:10,B:8,C:4}[trial];
    assert.deepEqual(states,[false,true].map(active=>[active,width-1,66,trial==='A'?12:16,8,gap,true]));
  }
  // V18 keeps V17 B's buttons fixed even when the name moves or disappears.
  assert.equal(await read("document.querySelector('#narrow-trial').value"),'B');
  for (const trial of ['A','B','C']) for (const width of [200,216,231,232,264,232,231]) {
    const result = await read(`[true,false].map(offline => {
      const el = id => document.getElementById(id);
      el('profile-trial').value = 'B';
      el('dock-width').value = '${width}';
      el('profile-offline').checked = offline;
      el('narrow-trial').value = '${trial}';
      el('narrow-trial').dispatchEvent(new Event('change'));
      const strip = el('dock-sample').querySelector('.identity');
      const avatar = strip.querySelector('.self-avatar-wrap');
      const meta = strip.querySelector('.self-meta');
      const controls = strip.querySelector('.me-controls');
      return [strip.offsetHeight,meta.offsetWidth,avatar.title,
        getComputedStyle(meta).clipPath !== 'none',
        strip.getBoundingClientRect().bottom-controls.getBoundingClientRect().bottom,
        strip.scrollWidth === strip.clientWidth];
    })`);
    const hidden=trial==='B' && width<232, stacked=trial==='C' && width<232;
    assert.deepEqual(result,['Offline','Online'].map(state=>[stacked?96:66,
      hidden?1:width-(stacked?67:189),hidden?'Jamie — '+state:'',hidden,stacked?11.5:21,true]));
  }
  // V19. Open the sample connection details with the keyboard on each side of the threshold.
  assert.equal(await read("document.querySelector('#latency-trial').value"),'B');
  for (const trial of ['A','B','C']) for (const width of [200,231,232,264]) {
    const anchor = await read(`(() => {
      const el = id => document.getElementById(id);
      el('dock-width').value = '${width}';
      el('latency-trial').value = '${trial}';
      el('latency-state').value = 'slow';
      el('latency-state').dispatchEvent(new Event('change'));
      const ping = el('voice-dock').querySelector('.ping');
      ping.scrollIntoView({block:'center'});
      ping.focus();
      return [!!ping.querySelector('.bars'),ping.offsetHeight,ping.getAttribute('aria-label')];
    })()`);
    assert.deepEqual(anchor,[trial!=='A' && width<232,24,'Connection details · Voice connected · ok · 124 ms']);
    assert.equal(await read(`(() => {
      const width=document.getElementById('dock-width');
      const button=document.activeElement;
      for (const w of ['231','232','${width}']) {
        width.value=w;
        width.dispatchEvent(new Event('change'));
        if(document.activeElement!==button)return false;
      }
      return true;
    })()`),true);
    for (const [key,code] of [['Enter',13],['Escape',27]]) {
      await setupKey(key,code);
      const active=key==='Enter'?'#dock-details button':'#voice-dock .ping';
      assert.deepEqual(await read(`[document.querySelector('#dock-details').matches(':popover-open'),
        document.activeElement.matches('${active}')]`), [key==='Enter',true],`V19 ${trial} ${width} ${key}`);
    }
  }
  // V20 uses the same labelled button and microphone glyph as the Listen only dock.
  assert.equal(await read("document.querySelector('#listen-trial').value"),'A');
  for (const trial of ['A','B','C']) for (const width of [200,216,232,264,380]) {
    const state=await read(`(() => {
      const el=id=>document.getElementById(id);
      el('dock-width').value='${width}';
      el('listen-trial').value='${trial}';
      el('listen-trial').dispatchEvent(new Event('change'));
      const buttons=el('sample-listen-actions'),mic=buttons.firstElementChild;
      const label=mic.querySelector('.vc-label');
      mic.focus();
      return [label.textContent, label.scrollWidth<=label.clientWidth, mic.getAttribute('aria-label'),
        mic.querySelector('svg').getBoundingClientRect().width>0, buttons.lastElementChild.offsetWidth>=30,
        buttons.offsetHeight,el('sample-call-actions').hidden];
    })()`);
    const short=trial==='A' || (trial==='C' && width<264);
    assert.deepEqual(state,[short?'Turn on mic':'Turn on microphone',true,'Turn on microphone',
      trial!=='B',true,30,true],`V20 ${trial} ${width}: ${state}`);
    await setupKey('Enter',13);
    assert.match(await read("document.getElementById('dock-result').textContent"),/No microphone access/);
  }
  // V21. Simulation only. The profile action never requests audio.
  assert.equal(await read("document.querySelector('#profile-mic-trial').value"),'A');
  for (const width of [200,232,264,380]) for (const trial of ['base','A','B','C']) {
    const state=await read(`(() => {
      const el=id=>document.getElementById(id);
      el('dock-width').value='${width}';
      el('listen-trial').value='A';
      el('profile-trial').value='B';
      el('narrow-trial').value='B';
      el('latency-trial').value='B';
      el('profile-mic-trial').value='${trial}';
      el('profile-mic-trial').dispatchEvent(new Event('change'));
      const strip=el('dock-sample').querySelector('.identity');
      const mic=strip.querySelector('.me-controls button');
      mic.focus();
      el('dock-result').textContent='';
      return [mic.getAttribute('aria-label'),mic.title,mic.getAttribute('aria-pressed'),
        mic.getAttribute('aria-disabled'),mic.querySelector('use').getAttribute('href'),
        mic.offsetWidth,mic.offsetHeight,strip.offsetHeight,document.activeElement===mic];
    })()`);
    const label=trial==='base'?'Unmute':trial==='B'?'Listen only. Use Turn on mic above.':'Turn on microphone';
    assert.deepEqual(state,[label,label,trial==='base'?'true':null,trial==='B'?'true':null,
      trial==='C'?'#i-profile-mic-plus':'#i-micoff',32,32,66,true]);
    await setupKey('Enter',13);
    assert.match(await read("document.getElementById('dock-result').textContent"),
      trial==='B'?/Use Turn on mic above/:/would request microphone access/);
  }
  // V22 only simulates the shortcut. No operating system bindings or media access.
  assert.equal(await read("document.querySelector('#mute-shortcut-trial').value"),'A');
  for (const windowState of ['front','back']) for (const trial of ['base','A','B','C']) {
    const direct=trial==='base'||trial==='A';
    const after=await read(`(() => {
      const el=id=>document.getElementById(id);
      el('mute-shortcut-trial').value='${trial}';
      el('mute-window').value='${windowState}';
      el('mute-press').focus();
      el('mute-press').click();
      return [el('mute-confirm').open,el('sample-listen-actions').hidden,
        el('mute-return').hidden,document.activeElement===el('mute-press')];
    })()`);
    const ask=trial==='B'&&windowState==='front';
    assert.deepEqual(after,[ask,direct,windowState==='front',!ask]);
    if(windowState==='back') await read("document.getElementById('mute-return').click()");
    if(trial==='B'){
      assert.equal(await read("document.activeElement.matches('#mute-confirm .confirm-cancel')"),true);
      await setupKey('Escape',27);
      await read("new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(()=>r(true))))");
      assert.equal(await read("document.activeElement.id"),'mute-press');
      assert.equal(await read("document.getElementById('sample-listen-actions').hidden"),false);
      await read("document.getElementById('mute-press').click();document.querySelector('#mute-confirm .confirm-send').click()");
      await read("new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(()=>r(true))))");
      assert.equal(await read("document.getElementById('sample-listen-actions').hidden"),true);
    }
    await read("document.getElementById('mute-reset').click()");
  }
  // V23 shows what the selected command will do before activation.
  assert.deepEqual(await read(`[document.getElementById('mute-command-trial').value,
    document.querySelector('#mute-command-run .slash-desc').textContent]`),['A','Turn on your mic']);
  // V24. An earlier self-mute clears on successful activation only.
  assert.equal(await read("document.getElementById('prior-trial').value"),'A');
  for (const [mode, state, message] of [
    ['denied','denied','Microphone access denied.'],
    ['ptt','on','Mic ready. Hold to talk.'],
    ['voice','on','Mic on in Lounge.']
  ]) {
    assert.deepEqual(await read(`(() => {
      const el=id=>document.getElementById(id);
      el('prior-input').value='${mode}';
      el('prior-reset').click();
      const prior=el('prior-sample').dataset.state;
      el('prior-start').click();
      return [prior,el('prior-sample').dataset.state,el('prior-notice').textContent];
    })()`),['listen', state, message]);
  }
  // V25. Restoring incoming audio never runs a previously blocked mic request.
  assert.equal(await read("document.getElementById('deaf-trial').value"),'A');
  for (const route of ['button','page','global']) {
    const steps=await read(`(() => {
      const el=id=>document.getElementById(id);
      const state=()=>[el('deaf-sample').dataset.state,el('deaf-sample').dataset.deaf];
      el('deaf-route').value='${route}';
      el('deaf-reset').click();
      el('deaf-start').click();
      const first=state();
      el('deaf-restore').click();
      const restored=state();
      el('deaf-start').click();
      return [first,restored,state()];
    })()`);
    assert.deepEqual(steps,[['blocked','true'],['listen','false'],['on','false']],route);
  }
  // V26. Lifting a moderator mute never starts a listener's microphone.
  assert.equal(await read("document.getElementById('moderator-trial').value"),'A');
  for (const mode of ['voice','ptt','denied']) {
    const steps=await read(`(() => {
      const el=id=>document.getElementById('moderator-'+id);
      el('input').value='${mode}';
      el('reset').click();
      return ['start','lift','start'].map(action=>{
        el(action).click();
        return [el('sample').dataset.state,el('sample').dataset.held];
      });
    })()`);
    assert.deepEqual(steps,[['blocked','true'],['listen','false'],[mode==='denied'?'denied':'on','false']],mode);
  }
  // V27. The phone bar can simulate a tap without touching audio devices.
  assert.equal(await read("document.getElementById('pill-trial').value"),'B');
  for(const choice of ['A','B','C']){
    const checks=await read(`(() => {
      const el=id=>document.getElementById('pill-'+id);
      el('trial').value='${choice}';
      return ['listen','deaf','moderator','denied','ptt'].map(state=>{
        el('state').value=state;
        el('reset').click();
        const pill=el('demo').firstElementChild, mic=pill.querySelector('.ib');
        const before=[mic.disabled,mic.getAttribute('aria-pressed'),mic.getAttribute('aria-label'),mic.offsetWidth>=44&&mic.offsetHeight>=44];
        mic.click();
        return [...before,pill.dataset.state];
      });
    })()`);
    const current=choice==='A';
    for (const [i,state] of ['listen','deaf','moderator','denied','ptt'].entries()){
      const reason={deaf:'Undeafen first',moderator:'Muted by a moderator'}[state];
      assert.deepEqual(checks[i],[current||!!reason,current?'true':null,reason||(current?'Listening only':'Turn on microphone'),true,
        current||reason?state:({listen:'active',denied:'failed',ptt:'ready'})[state]],choice+' '+state);
    }
  }
  const phoneMic=await read(`(() => {
    const el=id=>document.getElementById('pill-'+id);
    el('state').value='listen';
    el('trial').value='B';
    el('reset').click();
    const mic=el('demo').querySelector('.ib');
    const paint=()=>[mic.querySelector('use').getAttribute('href'),mic.classList.contains('is-off'),
      mic.getAttribute('aria-pressed'),mic.getAttribute('aria-label'),mic.offsetWidth,mic.offsetHeight];
    const before=paint();
    mic.click();
    return [before,paint()];
  })()`);
  assert.deepEqual(phoneMic,[['#i-micoff',false,null,'Turn on microphone',44,44],['#i-mic',false,'false','Mute',44,44]]);
  // V28. A command in a hidden tab must never be deferred until the tab returns.
  assert.equal(await read("document.getElementById('system-trial').value"),'B');
  const visibilitySteps=await read(`(() => {
    const el=id=>document.getElementById('system-'+id);
    el('view').value='hidden';
    el('mode').value='voice';
    el('reset').click();
    return ['press','return','press'].map(action=>{
      el(action).click();
      const {request,connected,sound}=el('sample').dataset;
      return [el('sample').hidden,request,connected,sound];
    });
  })()`);
  assert.deepEqual(visibilitySteps,[[true,'false','false','false'],[false,'false','false','false'],[false,'true','true','true']]);
  for (const choice of ['A','B','C']) for (const view of ['visible','hidden']) {
    const direct=choice==='A'||(choice==='B'&&view==='visible');
    const results=await read(`(() => {
      const el=id=>document.getElementById('system-'+id);
      el('trial').value='${choice}';
      el('view').value='${view}';
      return ['voice','prior','ptt','denied','missing','permission','deaf','moderator','connecting','unsupported'].map(mode=>{
        el('mode').value=mode;
        el('reset').click();
        el('press').click();
        el('press').click();
        const {request,connected,live,sound}=el('sample').dataset;
        return [mode,request,connected,live,sound,el('press').disabled];
      });
    })()`);
    for (const [mode,...values] of results){
      const request=direct&&!['deaf','moderator','connecting','unsupported'].includes(mode);
      const success=direct&&['voice','prior','ptt'].includes(mode);
      assert.deepEqual(values,[String(request),String(success),String(success&&mode!=='ptt'),String(success),true],
        choice+' '+view+' '+mode);
    }
  }
  // V29. The mic drawing belongs to the single button that opens the call.
  assert.equal(await read("document.getElementById('chip-trial').value"),'B');
  for(const choice of ['A','B','C']){
    const checks=await read(`(() => {
      const el=id=>document.getElementById('chip-'+id);
      el('trial').value='${choice}';
      el('names').value='long';
      return ['listen','on','deaf','moderator','muted','connecting','ptt','missing'].map(mode=>{
        el('state').value=mode;
        el('state').dispatchEvent(new Event('change'));
        const header=el('example'),chip=header.querySelector('.hchip');
        (chip.querySelector('.chip-state')||chip).click();
        return {width:chip.offsetWidth,height:chip.offsetHeight,overflow:header.scrollWidth-header.clientWidth,
          name:chip.getAttribute('aria-label'),buttons:header.querySelectorAll('button').length,
          opens:el('outcome').textContent.startsWith('Opens the call'),pressed:chip.hasAttribute('aria-pressed')};
      });
    })()`);
    if(choice==='B'){
      assert.equal(new Set(checks.map(r=>r.width)).size,1);
      const symbols=await read(`['listen','on','muted','deaf','moderator','ptt','connecting'].map(value=>{
        const state=document.getElementById('chip-state');
        state.value=value;
        state.dispatchEvent(new Event('change'));
        const slot=document.querySelector('#chip-example .chip-state');
        return slot.querySelector('use')?.getAttribute('href')||slot.textContent;
      })`);
      assert.deepEqual(symbols,['#i-micoff','#i-mic','#i-micoff','#i-headoff','#i-micoff','#i-mic','…']);
    }
    for (const [i,row] of checks.entries()){
      assert.equal(row.buttons,1);
      assert(row.opens&&!row.pressed&&row.height>=44&&row.overflow<=1,choice+' '+JSON.stringify(row));
      assert(row.name.includes('Lounge and late-night games'));
      assert(row.name.includes(['Listening only','Mic on','Deafened','Muted by a moderator','Muted','Connecting','Push-to-talk','Listening only'][i]));
    }
  }
  // V30. One explicit action on the phone stage, with the same name at every width.
  assert.equal(await read("document.getElementById('listener-trial').value"),'B');
  assert.deepEqual(await read(`[...document.querySelectorAll('#listener-demo .listener-copy :is(b,.mono-sub)')].map(n=>n.textContent)`),
    ['Listening only','Your mic is off']);
  for(const choice of ['A','B','C']){
    const checks=await read(`(() => {
      const el=id=>document.getElementById('listener-'+id);
      el('trial').value='${choice}';
      return ['listen','long','deaf','moderator','pending'].map(state=>{
        el('state').value=state;
        el('reset').click();
        const bar=el('demo').querySelector('.call-state'),button=bar.querySelector('button');
        const title=button.getAttribute('aria-label'),label=button.textContent;
        const before=button.getBoundingClientRect();
        const overflow=bar.scrollWidth-bar.clientWidth;
        button.click();
        button.click();
        return {state,title,label,overflow,width:before.width,height:before.height,disabled:button.disabled,
          feedback:el('outcome').textContent};
      });
    })()`);
    for (const row of checks){
      assert.equal(row.title,'Turn on microphone');
      assert.equal(row.label,choice==='B'?'Turn on mic':'Turn on microphone');
      assert(row.width>=44&&row.height>=44&&row.overflow<=1,choice+' '+JSON.stringify(row));
      const blocked=['deaf','moderator'].includes(row.state);
      assert.equal(row.disabled,!blocked);
      assert.match(row.feedback,blocked?/Undeafen|moderator/:/One request pending/);
    }
  }
  // V31. Opening Help must preserve the horizontal position of both actions.
  assert.equal(await read("document.getElementById('denial-trial').value"),'A');
  for(const choice of ['A','B','C']){
    const result=await read(`(() => {
      const el=id=>document.getElementById('denial-'+id);
      el('trial').value='${choice}';
      el('result').value='denied';
      el('reset').click();
      const demo=el('demo'),[help,retry]=demo.querySelectorAll('.banner-actions button');
      const toast=demo.querySelector('.stream-toast'),hint=document.getElementById(help.getAttribute('aria-controls'));
      const positions=()=>[help,retry].map(n=>n.getBoundingClientRect().x);
      const start=positions(),initial=[toast.checkVisibility(),hint.checkVisibility()];
      (toast.hidden?help:toast.querySelector('button')).click();
      const noticeHandled=toast.hidden&&('${choice}'!=='A'||(document.activeElement===help&&hint.checkVisibility()));
      const stable=positions().every((x,i)=>Math.abs(x-start[i])<=.5);
      const toggled=help.getAttribute('aria-expanded')===String(hint.checkVisibility());
      retry.click();
      const repeat=hint.checkVisibility()&&toast.hidden&&help.getAttribute('aria-expanded')==='true';
      el('result').value='success';
      retry.click();
      const cleared=demo.hidden&&document.activeElement===el('reset');
      return {initial,stable,toggled,repeat,cleared,noticeHandled};
    })()`);
    assert.deepEqual(result,{initial:[choice==='A',choice==='C'],stable:true,toggled:true,repeat:true,cleared:true,noticeHandled:true},choice);
  }
  assert.equal(await read("document.getElementById('chat-block-trial').value"),'B');
  for(const choice of ['A','B','C'])for(const view of ['reading','typing']){
    const result=await read(`(() => {
      const el=id=>document.getElementById('chat-block-'+id), demo=el('demo');
      el('trial').value='${choice}';
      el('view').value='${view}';
      el('reset').click();
      const notice=demo.querySelector('.stream-toast'), bar=demo.querySelector('.call-state');
      const indicator=demo.querySelector('${view==='reading'?'.call-pill-open':'.hchip'}');
      const blocked=()=>indicator.checkVisibility()&&indicator.getAttribute('aria-label').includes('Microphone blocked');
      const first=[notice.checkVisibility(),blocked(),bar.checkVisibility()];
      el('expire').click();
      const later=[notice.checkVisibility(),blocked()];
      el('reset').click();
      if(!notice.hidden)notice.querySelector('button').click();
      const help=demo.querySelector('#chat-block-guidance').checkVisibility()&&notice.hidden;
      bar.querySelector('.banner-actions button:last-child').click();
      const cleared=!demo.querySelector('[data-blocked]')&&demo.querySelector('.ib').getAttribute('aria-label')==='Mute';
      return {first,later,help,success:cleared&&demo.hidden&&document.activeElement===el('reset')};
    })()`);
    assert.deepEqual(result,{first:[choice!=='C',choice==='B',choice==='C'],later:[false,choice==='B'],help:true,success:true},choice+' '+view);
  }
  assert.equal(await read("document.getElementById('device-error-trial').value"),'C');
  for(const choice of ['A','B','C'])for(const issue of ['missing','busy','saved','other']){
    const result=await read(`(() => {
      const el=id=>document.getElementById('device-error-'+id);
      el('trial').value='${choice}';
      el('issue').value='${issue}';
      el('reset').click();
      const demo=el('demo'),[extra,retry]=demo.querySelectorAll('button'), input=el('field').querySelector('select');
      const action=extra.hidden?'':extra.textContent, label=retry.textContent;
      let toggled=true;
      if(action){
        extra.click();
        const target=document.getElementById(extra.getAttribute('aria-controls'));
        toggled=target.checkVisibility()&&extra.getAttribute('aria-expanded')==='true';
        if(action==='Choose input'){
          input.value=input.value==='default'?'headset':'default';
          input.dispatchEvent(new Event('change'));
          toggled&&=document.activeElement===input&&el('outcome').textContent.includes(input.selectedOptions[0].text+' selected. Tap Try again')&&!demo.hidden;
        }
        extra.click();
        toggled&&=target.hidden&&extra.getAttribute('aria-expanded')==='false';
      }
      const blocked=['deaf','moderator'].every(state=>{
        el('result').value=state;
        retry.click();
        return !demo.hidden&&el('outcome').textContent.includes('Mic stays off');
      });
      el('result').value='failed';
      retry.click();
      const updated=demo.querySelector('b').textContent==='No microphone found'&&document.activeElement===retry;
      el('result').value='success';
      retry.click();
      return {action,label,toggled,blocked,updated,success:demo.hidden&&document.activeElement===el('reset')};
    })()`);
    const action=choice==='A'?'Show help':choice==='C'&&['busy','saved'].includes(issue)?'Choose input':'';
    const label=choice==='B'&&issue==='saved'?'Try default mic':'Try again';
    assert.deepEqual(result,{action,label,toggled:true,blocked:true,updated:true,success:true},choice+' '+issue);
  }
  assert.equal(await read("document.getElementById('recovery-people-trial').value"),'B');
  for(const width of [320,820]){
    await resize(width);
    for(const choice of ['A','B','C'])for(const count of [1,2,5,12]){
      const row=await read(`(() => {
        const el=id=>document.getElementById('recovery-people-'+id),demo=el('demo');
        el('trial').value='${choice}';
        el('count').value='${count}';
        el('state').value='hidden';
        el('trial').dispatchEvent(new Event('change'));
        const strip=demo.querySelector('.people-trial'),tiles=demo.querySelector('.people-tiles'),trigger=demo.querySelector('.people-trigger');
        const more=strip.querySelector('.people-more'),shown=strip.querySelectorAll('button:not(.people-more)').length;
        const buttons=[trigger,...strip.children].filter(b=>b.checkVisibility());
        const fits=buttons.every(b=>b.offsetWidth>=44&&b.offsetHeight>=44)&&strip.scrollWidth<=strip.clientWidth+1;
        const opener=trigger.hidden?more:trigger;
        const total=shown+(more?Number(more.textContent):0);
        const ring=!more||!!more.querySelector('.people-wave');
        demo.querySelector('.banner-actions button').click();
        const field=demo.querySelector('select');
        const selected=field.checkVisibility()&&document.activeElement===field;
        if(opener){opener.focus({preventScroll:true});opener.click()}
        return {fits,ring,selected,total,views:[tiles.checkVisibility(),strip.checkVisibility(),trigger.checkVisibility()],
          length:document.querySelectorAll('dialog.people-list[open] .people-item').length};
      })()`);
      const opens=choice==='C'||(choice==='B'&&count>2);
      assert.deepEqual(row,{fits:true,ring:true,selected:true,total:choice==='B'?count:0,
        views:['A','B','C'].map(v=>v===choice),length:opens?count:0},[width,choice,count].join(' '));
      if(opens){
        for(const type of ['keyDown','keyUp'])await page.send('Input.dispatchKeyEvent',{type,key:'Escape',code:'Escape',windowsVirtualKeyCode:27});
        await read('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(()=>resolve(true))))');
        assert.equal(await read("!document.querySelector('.people-list[open]')&&document.activeElement.matches('.people-trigger,.people-more')"),true);
      }
    }
  }
  assert.equal(await read(`(() => {
    const el=id=>document.getElementById('recovery-people-'+id);
    el('trial').value='B';
    el('height').value='tiny';
    el('height').dispatchEvent(new Event('change'));
    const compact=el('demo').querySelector('.people-trigger').checkVisibility();
    el('height').value='short';
    el('height').dispatchEvent(new Event('change'));
    return compact&&el('demo').querySelector('.people-trial').checkVisibility();
  })()`),true);
  await resize(1240);
  assert.equal(await read("document.getElementById('landscape-chat-trial').value"),'C');
  assert.equal(await read("document.getElementById('landscape-chat-tools').value"),'B');
  assert.equal(await read("document.getElementById('landscape-chat-key').value"),'C');
  await read("document.getElementById('landscape-chat-key').value=''");
  for(const size of [568,667,844])for(const choice of ['A','B','C']){
    const result=await read(`(() => {
      const el=id=>document.getElementById('landscape-chat-'+id),demo=el('demo');
      const draft=demo.querySelector('textarea'), input=demo.querySelector('select');
      const [toggle,retry]=demo.querySelectorAll('.banner-actions button');
      el('size').value='${size}';
      el('trial').value='${choice}';
      draft.value='I can hear everyone.';
      draft.setSelectionRange(3,3);
      el('reset').click();
      const box=n=>n.getBoundingClientRect();
      const first=box(retry),log=demo.querySelector('.trial-log'),openHeight=log.clientHeight;
      toggle.click();
      const second=box(retry),stable=Math.abs(first.x-second.x)<=.5&&Math.abs(first.y-second.y)<=.5;
      toggle.click();
      const focus=document.activeElement===input;
      const tools=[...demo.querySelectorAll('.tb > button')].filter(n=>n.checkVisibility()).map(box);
      const touch=tools.every(r=>r.height>=44&&r.width>=44);
      const centers=tools.every(r=>Math.abs(r.y+r.height/2-box(draft).y-box(draft).height/2)<=.5);
      const split=box(log).x>=box(input).right;
      input.value='default';
      input.dispatchEvent(new Event('change'));
      const off=el('outcome').textContent.includes('still off');
      retry.click();
      return {stable,touch,centers,split,focus,off,openHeight,draft:draft.value,caret:draft.selectionStart,
        success:demo.querySelector('.call-state').hidden&&document.activeElement===el('reset')};
    })()`);
    const {openHeight,...checks}=result;
    assert.deepEqual(checks,{stable:true,touch:true,centers:choice!=='A',split:choice==='C',focus:true,off:true,
      draft:'I can hear everyone.',caret:3,success:true},size+' '+choice);
    if(choice==='C')assert.ok(openHeight>=88,'Landscape split leaves room for messages at '+size);
  }
  // V36 · The same field and Send button stay put while tools open and close.
  for(const size of [568,667,844])for(const choice of ['A','B','C']){
    const result=await read(`(() => {
      const el=id=>document.getElementById('landscape-chat-'+id),demo=el('demo');
      el('trial').value='C';
      el('size').value='${size}';
      el('tools').value='${choice}';
      el('reset').click();
      const form=demo.querySelector('.comp'),draft=form.querySelector('textarea'),plus=form.querySelector('.trial-attach');
      const group=form.querySelector('.trial-tools'),send=form.querySelector('.send'),log=demo.querySelector('.trial-log');
      const box=n=>n.getBoundingClientRect();
      draft.value='Trying the headset.';draft.oninput();draft.setSelectionRange(3,3);
      log.scrollTop=5;
      const snapshot=()=>[box(draft).x,box(draft).width,box(send).x,box(send).y,log.scrollTop,draft.value,draft.selectionStart];
      const before=snapshot();
      plus.click();
      const mode=form.dataset.tools;
      if(mode==='A')return [mode,group.hidden,plus.getAttribute('aria-label')];
      const buttons=[...group.children].filter(b=>b.checkVisibility());
      const usable=buttons.every(b=>box(b).width>=44&&box(b).height>=44)&&box(group).bottom<=box(form).top;
      const opened=plus.getAttribute('aria-expanded')==='true'&&document.activeElement===buttons[0];
      const unchanged=JSON.stringify(before)===JSON.stringify(snapshot());
      buttons[0].dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
      const closed=group.hidden&&document.activeElement===plus&&plus.getAttribute('aria-expanded')==='false';
      plus.click();buttons.at(-1).click();
      const picked=group.hidden&&document.activeElement===plus&&el('outcome').textContent.startsWith('GIF');
      plus.click();plus.click();
      const toggled=group.hidden;
      plus.click();demo.querySelector('.banner-actions button:last-child').click();
      return [mode,buttons.map(b=>b.textContent).join(','),usable,opened,unchanged,closed,picked,toggled,
        group.hidden&&el('tools').disabled&&draft.value===before[5]&&draft.selectionStart===3];
    })()`);
    assert.deepEqual(result,choice==='A'||size===844?['A',true,'Add attachment']:
      [choice,choice==='B'?'Attach,Emoji,GIF':'Attach,GIF',true,true,true,true,true,true,true],size+' '+choice);
  }
  // V37 · Simulate the visible area above a keyboard, then return to the same draft and input.
  for(const size of [568,667,844])for(const choice of ['A','B','C']){
    const result=await read(`(() => {
      const el=id=>document.getElementById('landscape-chat-'+id),demo=el('demo');
      const draft=demo.querySelector('textarea'),input=demo.querySelector('select'),log=demo.querySelector('.trial-log');
      const status=demo.querySelector('.key-status'),leave=demo.querySelector('.key-leave');
      el('trial').value='C';el('tools').value='B';el('size').value='${size}';el('reset').click();
      input.value='default';
      draft.value='Trying the headset.';draft.oninput();draft.setSelectionRange(4,4);
      const key=el('key');
      const show=()=>{key.value='${choice}';key.dispatchEvent(new Event('change'))};
      const box=n=>n.getBoundingClientRect();
      log.scrollTop=log.scrollHeight;show();
      const ctr=n=>box(n).y+box(n).height/2;
      const send=demo.querySelector('.send'),plus=demo.querySelector('.trial-attach');
      const tools=[send,plus,draft].every(n=>box(n).height>=44&&box(n).width>=44&&Math.abs(ctr(n)-ctr(draft))<=.5);
      const visible=[status,leave,demo.querySelector('.call-dock'),demo.querySelector('.call-state')].map(n=>n.checkVisibility());
      const fits=box(log).height>=22&&box(send).bottom<=box(demo.querySelector('.key-surface')).top+.5&&
        (!visible[0]||box(status).height>=44)&&(!visible[1]||box(leave).height>=44);
      const active=key.value;
      demo.querySelector('.key-surface button').click();
      const closed=document.activeElement===draft&&!key.value&&demo.querySelector('.call-dock').checkVisibility();
      if(active!=='A'){show();status.click()}
      return {tools,visible,fits,closed,restored:!key.value&&input.value==='default'&&
        (active==='A'||document.activeElement===input)&&draft.value==='Trying the headset.'&&draft.selectionStart===4};
    })()`);
    assert.deepEqual(result,{tools:true,visible:[choice!=='A',choice==='B',false,choice==='A'],fits:true,closed:true,restored:true},size+' '+choice);
  }
  // V38 · Correlate strip and tool centres in the same frame.
  assert.equal(await read("document.getElementById('bottom-trial').value"),'C');
  for(const [option,height,offset] of [['A',56,27.5],['B',75,37],['C',66,37]]){
    const geometry=await read(`(() => {
      const demo=document.getElementById('bottom-demo'),trial=document.getElementById('bottom-trial');
      trial.value='${option}';trial.dispatchEvent(new Event('change'));
      const centre=node=>{const r=node.getBoundingClientRect();return demo.getBoundingClientRect().bottom-r.y-r.height/2};
      return [demo.querySelector('.identity').offsetHeight,
        ...[...demo.querySelectorAll('.self-avatar-wrap,.me-controls button,.bottom-row')].map(centre)];
    })()`);
    assert.deepEqual(geometry,[height,offset,offset,offset,offset,37,37],option+' desktop bottom lines');
  }
  // W15 · Inline actions, menu handoff and a draft that survives a width change.
  assert.equal(await read("document.getElementById('reply-tools-spacing').value"),'B');
  // Isolate W15–W17 from the later narrow touch layout.
  await read("document.getElementById('reply-tools-spacing').value='A'");
  assert.equal(await read("document.getElementById('reply-tools-trial').value"),'B');
  for(const option of ['A','B','C'])for(const touch of [false,true]){
    const result=await read(`(() => {
      const el=id=>document.getElementById('reply-tools-'+id),demo=el('demo');
      const form=demo.querySelector('.thread-comp'),draft=form.querySelector('textarea'),more=form.querySelector('.reply-more');
      const menu=demo.querySelector('[role=menu]'),tools=demo.querySelectorAll('.thread-tb button');
      function resize(width){el('size').value=width;el('size').dispatchEvent(new Event('change'))}
      const key=(n,key)=>n.dispatchEvent(new KeyboardEvent('keydown',{key,bubbles:true,cancelable:true}));
      draft.value='That looks sharper.';draft.setSelectionRange(3,3);
      el('trial').value='${option}';el('touch').checked=${touch};resize(240);
      const box=n=>n.getBoundingClientRect();
      const items=[...tools].filter(n=>n.checkVisibility());
      const valid=items.every(n=>box(n).width>=24&&box(n).height>=24&&Math.abs(box(demo).bottom-box(n).y-box(n).height/2-37)<=.5);
      const send=demo.querySelector('.thread-send').checkVisibility();
      const actions=items.map(n=>n.getAttribute('aria-label'));
      const grouped=!more.hidden;
      let menuOK=true;
      if(grouped){
        more.focus();key(more,'ArrowDown');
        const shown=[...menu.children].filter(n=>n.checkVisibility());
        menuOK=shown.length===('${option}'==='B'?2:3)&&document.activeElement===shown[0]&&
          box(menu).right<=box(form).right&&box(menu).bottom<=box(form).top;
        key(shown[0],'ArrowUp');
        menuOK=menuOK&&document.activeElement===shown.at(-1);
        key(shown.at(-1),'Escape');
        menuOK=menuOK&&menu.hidden&&document.activeElement===more;
        more.click();shown.at(-1).click();
        menuOK=menuOK&&el('result').textContent.includes('Slash commands')&&menu.hidden;
        more.click();resize(360);
        menuOK=menuOK&&more.hidden&&menu.hidden&&document.activeElement===tools[1];
        resize(240);
        menuOK=menuOK&&document.activeElement===more;
      }
      resize(360);
      return {valid,send,actions,menuOK,same:draft.value==='That looks sharper.'&&draft.selectionStart===3,wide:form.dataset.toolsTrial};
    })()`);
    assert.deepEqual(result,{valid:true,send:touch,actions:({A:['Emoji','GIFs','Slash commands'],B:['Emoji','More reply tools'],C:['More reply tools']})[option],
      menuOK:true,same:true,wide:'A'},'Reply tools '+option+' touch '+touch);
  }
  // W16 · Compare focus, first input, pointer changes and clearing a touch reply.
  assert.equal(await read("document.getElementById('reply-tools-send').value"),'B');
  for(const option of ['A','B','C'])for(const width of [240,248,300,360]){
    const steps=await read(`(async()=>{
      const el=id=>document.getElementById('reply-tools-'+id),demo=el('demo');
      const field=demo.querySelector('textarea'),send=demo.querySelector('.thread-send');
      const change=()=>el('touch').dispatchEvent(new Event('change'));
      const input=text=>{field.value=text;field.dispatchEvent(new Event('input',{bubbles:true}))};
      const snapshots=[];
      function snapshot(){
        snapshots.push({visible:send.checkVisibility(),disabled:send.disabled,
          positions:[field,...demo.querySelectorAll('button')].map(n=>{
            const r=n.getBoundingClientRect();return [r.left,r.width];
          })});
      }
      document.activeElement?.blur();await Promise.resolve();
      el('trial').value='B';el('send').value='${option}';el('size').value='${width}';el('touch').checked=true;
      input('');snapshot();field.focus();snapshot();input('T');snapshot();
      input('That looks sharper.');field.setSelectionRange(3,3);snapshot();
      el('touch').checked=false;change();snapshot();el('touch').checked=true;change();
      const saved=field.selectionStart===3&&field.value==='That looks sharper.'&&document.activeElement===field;
      input('  ');snapshot();field.blur();await Promise.resolve();snapshot();
      return {saved,visible:snapshots.map(s=>s.visible),disabled:snapshots.map(s=>s.disabled),
        stable:snapshots.every((s,i)=>i===4||JSON.stringify(s.positions)===JSON.stringify(snapshots[0].positions))};
    })()`);
    const always=option==='B',focused=option!=='A';
    assert.deepEqual(steps.visible,[always,focused,true,true,false,focused,always],option+' at '+width);
    assert.deepEqual(steps.disabled,[true,true,false,false,false,true,true]);
    assert.ok(steps.saved);
    if(always)assert.ok(steps.stable);
  }
  // W17 · Only the desktop touch Send target changes. Check the edges of its tap area.
  assert.equal(await read("document.getElementById('reply-tools-target').value"),'C');
  for(const [option,size] of [['A',28],['B',32],['C',44]])for(const width of [240,248,320,328,360]){
    const result=await read(`(() => {
      const el=id=>document.getElementById('reply-tools-'+id),demo=el('demo');
      const field=demo.querySelector('textarea'),send=demo.querySelector('.thread-send');
      const form=demo.querySelector('.thread-comp'),tools=demo.querySelector('.thread-tb');
      el('trial').value='B';el('send').value='B';el('touch').checked=true;
      el('target').value='${option}';el('size').value='${width}';
      const edit=text=>{field.value=text;field.dispatchEvent(new Event('input',{bubbles:true}))};
      edit('');const disabled=send.disabled&&send.checkVisibility(),initial=send.getBoundingClientRect();
      edit('Looks good.');send.scrollIntoView({block:'center',behavior:'instant'});
      const r=send.getBoundingClientRect(),cy=r.y+r.height/2,cx=r.x+r.width/2;
      const left=r.left-('${option}'==='B'?3:0),right=r.right+('${option}'==='B'?2:0);
      const half='${option}'==='A'?14:22;
      const hits=(x,y)=>send.contains(document.elementFromPoint(x,y));
      const hit=hits(left+.5,cy)&&hits(right-.5,cy)&&hits(cx,cy-half+.5)&&hits(cx,cy+half-.5)&&
        !hits(left-1,cy)&&!hits(right+1,cy)&&left>tools.getBoundingClientRect().right;
      const stable=initial.width===r.width&&initial.height===r.height;
      const aligned=Math.abs(demo.getBoundingClientRect().bottom-cy-37)<=.5;
      const inside=form.scrollWidth<=form.clientWidth;
      send.click();
      return {disabled,stable,aligned,inside,hit,width:r.width,height:r.height,cleared:!field.value&&send.disabled};
    })()`);
    assert.deepEqual(result,{disabled:true,stable:true,aligned:true,inside:true,hit:true,width:size,height:size,cleared:true},option+' at '+width);
  }
  // W18 · Measure after each resize. Escape closes only the open menu.
  for(const spacing of ['A','B','C']){
    const states=await read(`(() => {
      const el=id=>document.getElementById('reply-tools-'+id),demo=el('demo');
      const form=demo.querySelector('.thread-comp'),field=form.querySelector('textarea');
      const more=form.querySelector('.reply-more'),menu=form.querySelector('[role=menu]');
      const send=form.querySelector('.thread-send'),buttons=[...form.querySelectorAll('.thread-tb button')];
      const box=n=>n.getBoundingClientRect();
      el('spacing').value='${spacing}';el('trial').value='B';el('send').value='B';el('target').value='C';el('touch').checked=true;
      field.value='Can you check this again?';field.focus();field.setSelectionRange(3,3);
      function resize(width){el('size').value=width;el('size').dispatchEvent(new Event('change'))}
      return [240,248,279,280,320,360,385,386,420,248].map(width=>{
        resize(width);
        const shown=buttons.filter(b=>b.checkVisibility());
        const aligned=[...shown,send].every(b=>Math.abs(box(demo).bottom-box(b).top-box(b).height/2-37)<=.5);
        const large=shown.every(b=>box(b).width>=44&&box(b).height>=44);
        const fits=form.scrollWidth<=form.clientWidth;
        const saved=field.value==='Can you check this again?'&&field.selectionStart===3;
        let keyboard=true;
        if(!more.hidden){
          more.click();
          const items=[...menu.children].filter(b=>b.checkVisibility());
          keyboard=items.length===4-shown.length&&document.activeElement===items[0]&&
            ('${spacing}'==='A'||items.every(b=>box(b).height>=44));
          document.activeElement.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true,cancelable:true}));
          keyboard=keyboard&&menu.hidden&&document.activeElement===more;
        }
        return {width,aligned,large,fits,saved,keyboard,count:shown.length,stacked:form.hasAttribute('data-stacked')};
      });
    })()`);
    for(const {width,...result} of states){
      const large=spacing!=='A';
      const count=width>=(large?386:325)?3:spacing==='C'&&width<280?1:2;
      assert.deepEqual(result,{aligned:true,large,fits:true,saved:true,keyboard:true,count,stacked:spacing==='B'&&width<280},spacing+' at '+width);
    }
  }
  // W19 · Keep chat controls clear of the field and the card edges.
  assert.equal(await read("document.getElementById('chat-tools-trial').value"),'C');
  await resize(1240);
  for(const trial of ['A','B','C'])for(const width of [360,420,600]){
    const result=await read(`(() => {
      const el=id=>document.getElementById('chat-tools-'+id),demo=el('demo');
      const field=demo.querySelector('textarea'),card=demo.querySelector('.comp');
      const controls=[...card.querySelectorAll('button')],send=controls.at(-1),box=n=>n.getBoundingClientRect();
      const change=()=>el('trial').dispatchEvent(new Event('change'));
      el('trial').value='${trial}';el('size').value='${width}';el('touch').checked=true;
      field.value='Test reply';change();field.focus();field.setSelectionRange(3,3);
      demo.scrollIntoView({block:'center',behavior:'instant'});
      const rows=controls.map(box);
      const aligned=rows.every(r=>Math.abs(box(demo).bottom-r.y-r.height/2-37)<=.5);
      const inside=rows.every(r=>r.left>=box(card).left&&r.right<=box(card).right&&
        r.bottom<=box(card).bottom&&r.top>=box(field).bottom-.5);
      const usable=rows.every((r,i)=>{
        const x=r.left+r.width/2,y=r.top+r.height/2;
        return [[r.left+.5,y],[r.right-.5,y],[x,r.top+.5],[x,r.bottom-.5]].every(([xx,yy])=>
          controls[i].contains(document.elementFromPoint(xx,yy)));
      });
      const full=rows.every((r,i)=>r.width>=44&&r.height>=44&&(!i||r.left-rows[i-1].right>=7.5));
      const height=box(card).height,size=box(send).width;
      el('touch').checked=false;change();
      const mouse=box(send).width===32&&box(controls[0]).width===30;
      el('touch').checked=true;change();
      const saved=document.activeElement===field&&field.selectionStart===3&&field.value==='Test reply';
      send.click();
      return {aligned,inside,usable,full,size,mouse,saved,steady:height===box(card).height,empty:send.disabled&&!field.value};
    })()`);
    assert.deepEqual(result,{aligned:true,inside:true,usable:true,full:trial==='C',size:trial==='A'?32:44,
      mouse:true,saved:true,steady:true,empty:true},trial+' at '+width);
  }
  // W20 · The outline changes independently of the button's hit area.
  assert.equal(await read("document.getElementById('reply-tools-face').value"),'B');
  await resize(1240);
  for(const forced of [false,true]){
    await page.send('Emulation.setEmulatedMedia',{features:[{name:'forced-colors',value:forced?'active':'none'}]});
    for(const face of ['A','B','C'])for(const width of [385,386,420]){
      const result=await read(`(() => {
        const el=id=>document.getElementById('reply-tools-'+id),demo=el('demo');
        const field=demo.querySelector('textarea'),form=demo.querySelector('.thread-comp');
        const chips=[...form.querySelectorAll('.thread-tb .chip')],gif=chips[0];
        const change=()=>el('face').dispatchEvent(new Event('change'));
        el('wide').click();el('trial').value='B';el('target').value='C';el('send').value='B';
        el('size').value='${width}';el('face').value='A';field.value='Test reply';change();
        field.focus();field.setSelectionRange(3,3);
        const box=n=>n.getBoundingClientRect(),initial=box(field);
        el('face').value='${face}';change();
        const same=initial.width===box(field).width&&initial.left===box(field).left;
        form.scrollIntoView({block:'center',behavior:'instant'});
        const grouped=gif.hidden,faces=chips.filter(n=>!n.hidden).map(n=>{
          const r=box(n),b=getComputedStyle(n,'::before'),x=r.left+22,y=r.top+22;
          const edges=[[x,r.top+.5],[x,r.bottom-.5],[r.left+.5,y],[r.right-.5,y]].every(([xx,yy])=>n.contains(document.elementFromPoint(xx,yy)));
          const inset=parseFloat(b.top)===9&&parseFloat(b.bottom)===9;
          const border=parseFloat(getComputedStyle(n).borderTopWidth);
          return [r.width,r.height,edges,border,inset?parseFloat(b.borderTopWidth):null];
        });
        el('touch').checked=false;change();
        const fine=chips.every(n=>box(n).height===26&&getComputedStyle(n,'::before').content==='none');
        el('touch').checked=true;change();
        const saved=document.activeElement===field&&field.selectionStart===3&&field.value==='Test reply';
        return {same,grouped,faces,fine,saved,height:box(form).height};
      })()`);
      const chip=[44,44,true,face==='A'?1:0,face==='A'?null:face==='B'?1:0];
      assert.deepEqual(result,{same:true,grouped:width<386,faces:width<386?[]:[chip,chip],fine:true,saved:true,height:46},
        'W20 '+face+' at '+width+' forced '+forced);
    }
  }
  await page.send('Emulation.setEmulatedMedia',{features:[]});
  // W21 · Check the first and last whole pixels of adjacent buttons, including Settings.
  await resize(1240);
  await read("document.getElementById('profile-touch').value='B'");
  const profileTargets = await read(`(() => {
    const el = id => document.getElementById(id);
    const strip = el('dock-sample').querySelector('.identity');
    const buttons = [...strip.querySelectorAll('.me-controls button')];
    const label = strip.querySelector('.self-meta');
    const avatar = strip.querySelector('.self-avatar-wrap');
    const trial = el('profile-touch'), initial = trial.value;
    el('profile-offline').checked = false;
    el('dock-active').checked = true;
    el('latency-state').value = 'call';
    buttons[2].focus({preventScroll:true});
    const failures = [];
    for (const choice of ['A','B','C']) for (const w of [200,215,216,231,232,248,255,256,264,380]) {
      el('dock-width').value = String(w);
      trial.value = choice;
      trial.dispatchEvent(new Event('change'));
      strip.scrollIntoView({block:'center',behavior:'instant'});
      const bounds = strip.getBoundingClientRect();
      const hidden = w < (choice === 'C' ? 256 : 232);
      const size = choice === 'A' ? 32 : 44;
      const gap = choice === 'B' ? 0 : choice === 'C' && w < 216 ? 4 : 8;
      const rects = buttons.map(b => b.getBoundingClientRect());
      const valid = rects.every(({x,y,width,height},i) =>
        width === size && height === size && bounds.bottom-y-height/2 === 37 &&
        (!i || x-rects[i-1].right === gap) &&
        [[0,size/2],[size-1,size/2],[size/2,0],[size/2,size-1]].every(([dx,dy]) =>
          buttons[i].contains(document.elementFromPoint(x+dx,y+dy))));
      if (!valid || bounds.height !== 66 || strip.scrollWidth > strip.clientWidth ||
          document.activeElement !== buttons[2] || bounds.right-rects[2].right !== (size===32?8:4) ||
          avatar.getBoundingClientRect().left-bounds.left !== 16 ||
          (getComputedStyle(label).clipPath !== 'none') !== hidden ||
          avatar.title !== (hidden ? 'Jamie — Online' : '')) failures.push([choice,w]);
    }
    trial.value = initial;
    el('dock-width').value = '264';
    trial.dispatchEvent(new Event('change'));
    return failures;
  })()`);
  assert.deepEqual(profileTargets, [], 'W21 profile control positions and hit areas');
  // W22 · Identity disclosure, keyboard return and the V18 boundary.
  assert.equal(await read("document.getElementById('profile-details-trial').value"),'A');
  await resize(1240);
  for (const choice of ['A','B','C']) {
    const initial = await read(`(() => {
      const trial=document.getElementById('profile-details-trial');
      trial.value='${choice}';
      trial.dispatchEvent(new Event('change'));
      const strip=document.querySelector('#dock-sample .identity');
      strip.scrollIntoView({block:'center',behavior:'instant'});
      const {panel,button}=strip.profileDetails;
      button?.focus({preventScroll:true});
      const rect=button?.getBoundingClientRect();
      return [panel.checkVisibility(),button?.getAttribute('aria-controls')===panel.id,
        rect?.width||0,rect?.height||0,strip.offsetHeight,panel.firstElementChild.textContent];
    })()`);
    assert.deepEqual(initial,[choice==='C',choice!=='C',choice==='C'?0:44,choice==='C'?0:44,66,'Jamie']);
    if(choice!=='C'){
      await setupKey('Enter',13);
      await read('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(()=>resolve(true))))');
      const open=await read(`(() => {
        const strip=document.querySelector('#dock-sample .identity'),{button,panel}=strip.profileDetails;
        const r=panel.getBoundingClientRect(),a=button.getBoundingClientRect();
        return [button.getAttribute('aria-expanded'),document.activeElement===button,panel.checkVisibility(),
          r.bottom<=a.top,r.left>=0 && r.right<=innerWidth,panel.lastElementChild.textContent];
      })()`);
      assert.deepEqual(open,['true',true,true,true,true,'Online']);
      await setupKey('Escape',27);
      assert.deepEqual(await read(`(() => {
        const {button,panel}=document.querySelector('#dock-sample .identity').profileDetails;
        return [button.getAttribute('aria-expanded'),document.activeElement===button,panel.checkVisibility()];
      })()`),['false',true,false]);
      if(choice==='A'){
        await setupKey(' ',32);
        assert.equal(await read("document.getElementById('profile-details').matches(':popover-open')"),true);
        await setupKey('Tab',9);
        assert.deepEqual(await read(`[document.getElementById('profile-details').matches(':popover-open'),
          document.activeElement===document.querySelector('#dock-sample .me-controls button')]`),[false,true]);
      }
    }
    assert.deepEqual(await read(`(() => {
      const strip=document.querySelector('#dock-sample .identity');
      const {button,panel}=strip.profileDetails;
      button?.click();
      const offline=document.getElementById('profile-offline');
      offline.checked=true;offline.dispatchEvent(new Event('change'));
      const status=panel.lastElementChild.textContent;
      button?.click();
      const width=document.getElementById('dock-width');
      width.value='232';width.dispatchEvent(new Event('change'));
      offline.checked=false;offline.dispatchEvent(new Event('change'));
      const meta=strip.querySelector('.self-meta');
      const clipped=[...meta.children].some(el=>el.clientWidth && el.scrollWidth>el.clientWidth);
      const reveal=document.getElementById('profile-details-trial').value==='A' && clipped;
      return [status,!!strip.profileDetails===reveal,!!strip.querySelector('.profile-reveal')===reveal,
        meta.hasAttribute('aria-hidden')===reveal];
    })()`),['Offline',true,true,true]);
  }
  await read("document.getElementById('profile-details-trial').value='A'");
  // W23 · Measure real button edges, the V16 visible insets and the height cost.
  await resize(1240);
  await read("document.getElementById('call-touch').value='B'");
  const callTouchFailures=await read(`(() => {
    const el=id=>document.getElementById(id);
    const panel=el('voice-dock').querySelector('.vc');
    const choices=el('call-touch'),saved=choices.value;
    const failures=[];
    for(const width of [200,201,208,209,216,231,232,233,264,380]) {
      for(const mode of ['call','three','listen']) {
        el('dock-width').value=String(width);
        el('latency-state').value=mode==='listen'?'listen':'call';
        el('call-invite').checked=mode!=='three';
        let baseline;
        for(const choice of ['A','B','C']) {
          choices.value=choice;
          choices.dispatchEvent(new Event('change'));
          panel.scrollIntoView({block:'center',behavior:'instant'});
          const bounds=panel.getBoundingClientRect();
          if(choice==='A')baseline=bounds.height;
          const actions=[...panel.querySelectorAll('.vc-btns button')].filter(n=>n.checkVisibility());
          const paired=choice==='C'&&mode==='call'&&width<233;
          const valid=actions.every((n,i)=>{
            const r=n.getBoundingClientRect(),face=getComputedStyle(n,'::before');
            const inset=k=>parseFloat(face[k])||0;
            const prev=i?actions[i-1].getBoundingClientRect():null;
            const first=i===0||paired&&i===2;
            const edge=(x,y)=>n.contains(document.elementFromPoint(x,y));
            const label=n.querySelector('.vc-label');
            return r.height===(choice==='A'?30:44)&&r.width>=(choice==='A'?24:44)&&
              r.height-inset('top')-inset('bottom')===30&&
              (!first||Math.abs(r.left+inset('left')-bounds.left-16)<.51)&&
              (first||r.left>=prev.right&&r.top===prev.top)&&
              (i!==actions.length-1||Math.abs(bounds.right-r.right+inset('right')-16)<.51)&&
              (!n.classList.contains('vc-turn-on')||label.scrollWidth<=label.clientWidth)&&
              edge(Math.ceil(r.left),r.top+15)&&edge(Math.floor(r.right-1),r.top+15)&&
              edge(r.left+20,Math.ceil(r.top))&&edge(r.left+20,Math.floor(r.bottom-1));
          });
          if(!valid||actions.length!==({call:4,three:3,listen:2})[mode]||
             actions.at(-1).dataset.action!=='leave-voice'||bounds.height!==baseline+(paired?52:0))
            failures.push([width,mode,choice]);
        }
      }
    }
    el('latency-state').value='call';
    el('dock-width').value='264';
    choices.value=saved;
    choices.dispatchEvent(new Event('change'));
    return failures;
  })()`);
  assert.deepEqual(callTouchFailures, [], 'W23 desktop call tap areas');
  // W24 · Keep a distinct route to the call when details change side or disappear.
  await read("document.getElementById('status-touch').value='B'");
  await resize(1240);
  const statusProblems=await read(`(() => {
    const el=id=>document.getElementById(id);
    const panel=el('voice-dock').querySelector('.vc'),status=panel.querySelector('.vc-status');
    const ping=panel.querySelector('.ping'),sample=el('dock-sample'),picker=el('status-touch');
    const failures=[],initial=picker.value;
    for(const w of [200,216,231,232,233,264,380])for(const mode of ['call','high','listen','missing','failed','connecting','retry']){
      el('dock-width').value=String(w);
      el('latency-state').value=mode;
      let height;
      for(const choice of ['A','B','C']){
        picker.value=choice;
        picker.dispatchEvent(new Event('change'));
        panel.scrollIntoView({block:'center',behavior:'instant'});
        if(choice==='A')height=panel.getBoundingClientRect().height;
        const x=sample.getBoundingClientRect().left+sample.clientLeft;
        const available=!['connecting','retry'].includes(mode);
        const hidden=available&&(w<232||mode==='missing'||mode==='failed');
        const atBars=hidden&&choice!=='C';
        const buttons=[...panel.querySelectorAll('.vc-top button')].filter(n=>n.checkVisibility());
        const row=panel.querySelector('.vc-btns:not([hidden])').getBoundingClientRect();
        const good=buttons.every((n,i)=>{
          const r=n.getBoundingClientRect(),hit=(x,y)=>n.contains(document.elementFromPoint(x,y));
          return (choice==='A'||r.width>=44&&r.height>=44)&&r.bottom<=row.top&&r.left>=x&&
            r.right<=x+w-5&&(!i||r.left>=buttons[i-1].getBoundingClientRect().right)&&
            hit(Math.ceil(r.left),r.y+r.height/2)&&hit(Math.floor(r.right-1),r.y+r.height/2)&&
            hit(r.x+r.width/2,Math.ceil(r.top))&&hit(r.x+r.width/2,Math.floor(r.bottom-1));
        });
        if(!good||panel.getBoundingClientRect().height!==height||buttons.length!==(available?2:1)||
          panel.querySelector('.bars').getBoundingClientRect().left-x!==16||
          status.firstElementChild.getBoundingClientRect().left-x!==(atBars&&choice==='B'?44:40)||
          !!ping.querySelector('.bars')!==atBars||!!ping.querySelector('svg')!==(hidden&&choice==='C')||
          !status.getAttribute('aria-label').startsWith('Return to the call')||
          !ping.getAttribute('aria-label').startsWith('Connection details'))failures.push([w,mode,choice]);
      }
    }
    picker.value=initial;
    el('latency-state').value='call';
    picker.dispatchEvent(new Event('change'));
    return failures;
  })()`);
  assert.deepEqual(statusProblems, [],'W24 target edges and text insets');
  for(const choice of ['B','C']){
    const kept=await read(`(() => {
      const el=id=>document.getElementById(id),ping=el('voice-dock').querySelector('.ping');
      const picker=el('status-touch'),width=el('dock-width');
      picker.value='${choice}';picker.dispatchEvent(new Event('change'));
      ping.focus();
      for(const w of [231,232,200]){
        width.value=String(w);width.dispatchEvent(new Event('change'));
        if(document.activeElement!==ping)return false;
      }
      return true;
    })()`);
    assert.equal(kept,true);
    await setupKey('Enter',13);
    assert.equal(await read("document.querySelector('#dock-details').matches(':popover-open')"),true);
    await setupKey('Escape',27);
    assert.equal(await read("document.activeElement.matches('#voice-dock .ping')"),true);
    await read("document.querySelector('#voice-dock .vc-status').click()");
    assert.match(await read("document.getElementById('dock-result').textContent"),/Return to the call/);
  }
  await read(`(() => {
    const picker=document.getElementById('status-touch');
    picker.value=picker.querySelector('option:default')?.value||'A';
    document.getElementById('dock-width').value='264';
    picker.dispatchEvent(new Event('change'));
  })()`);
  // W25 · Changing list density keeps the focused channel and the dock in place.
  await resize(1240);
  assert.equal(await read("document.getElementById('channel-rows').value"),'A');
  const channelFailures = await read(`(() => {
    const list=document.getElementById('channels'),problems=[];
    const pick=(id,value)=>{
      const select=document.getElementById(id);
      select.value=value;
      select.dispatchEvent(new Event('change'));
    };
    const rect=node=>node.getBoundingClientRect();
    const rows=[...list.querySelectorAll('.channel-section > button, .voice-channel')];
    const row=rows[7],toggle=list.querySelector('.sec-toggle');
    for(const width of [200,232,264,380]){
      pick('dock-width',String(width));
      row.focus({preventScroll:true});
      list.scrollTop+=rect(row).top-rect(list).top;
      const top=rect(row).top,base=rect(document.getElementById('voice-dock')).top;
      for(const [choice,h] of [['B',44],['C',40],['A',30]]){
        pick('channel-rows',choice);
        const fail=reason=>problems.push([width,choice,reason]);
        if(document.activeElement!==row||Math.abs(rect(row).top-top)>.5)fail('anchor');
        if(rect(document.getElementById('voice-dock')).top!==base)fail('dock');
        if(choice!=='A'&&rect(toggle).height!==h)fail('heading');
        if(rows.length!==20||rows.some(b=>rect(b).height!==h||b.scrollWidth>b.clientWidth+1||
          rect(b.querySelector('.channel-icon')).x-rect(list).x!==16||
          rect(b.querySelector('.channel-name')).x-rect(list).x!==40))fail('rows');
        if(choice!=='A')for(const share of list.querySelectorAll('[data-action=share-screen]')){
          const box=rect(share),voice=rect(share.previousElementSibling);
          if(box.height!==h||box.width!==h||box.left<voice.right||box.top!==voice.top||
            rect(share.parentElement.querySelector('.channel-meta')).right>box.left)fail('Go live');
        }
      }
    }
    toggle.click();
    if(toggle.getAttribute('aria-expanded')!=='false'||rect(row).height||!rect(rows[1]).height)problems.push('collapse');
    toggle.click();
    list.scrollTop=0;
    pick('dock-width','264');
    pick('channel-rows',document.querySelector('#channel-rows option:default')?.value||'A');
    return problems;
  })()`);
  assert.deepEqual(channelFailures, [], 'W25 channel rows, focus, disclosure and Go live');
  // W26 · Preserve W25 A, the LIVE face and the gap between the name and stream.
  assert.equal(await read("document.getElementById('people-rows').value"),'B');
  const peopleFailures = await read(`(() => {
    const list=document.getElementById('channels'),errors=[];
    const pick=(id,value)=>{
      const select=document.getElementById(id);
      select.value=value;
      select.dispatchEvent(new Event('change'));
    };
    document.getElementById('show-people').click();
    list.scrollIntoView({block:'center'});
    const tag=list.querySelector('.occupant-live-tag'),name=tag.closest('.room-member').firstElementChild;
    const rect=n=>n.getBoundingClientRect();
    const hit=(x,y)=>tag.contains(document.elementFromPoint(x,y));
    for(const width of [200,232,264,380]){
      pick('dock-width',String(width));
      tag.focus({preventScroll:true});
      for(const [choice,h] of [['B',30],['C',44],['A',28]]){
        pick('people-rows',choice);
        const b=rect(tag),p=rect(name),x=b.left+b.width/2,y=p.top+h/2;
        const fail=reason=>errors.push([width,choice,reason]);
        if(document.activeElement!==tag||rect(list.querySelector('.voice-channel')).height!==30)fail('focus or channel');
        if(b.height!==16||p.height!==h||Math.abs(b.top+8-y)>.5||b.left-p.right<8)fail('geometry');
        const half=choice==='A'?8:h/2;
        if(!hit(x,y-half+1)||!hit(x,y+half-1)||hit(x,y-half-1)||hit(x,y+half+1)||
          hit(p.right-1,y)||hit(b.right+7,y)!==(choice!=='A'))fail('target');
        name.click();
        if(!document.getElementById('dock-result').textContent.includes('Open profile'))fail('profile');
        tag.click();
        if(tag.getAttribute('aria-pressed')!=='true'||tag.firstElementChild.textContent!=='Stop')fail('watch');
        tag.click();
        if(tag.getAttribute('aria-pressed')!=='false'||tag.firstElementChild.textContent!=='LIVE')fail('stop');
      }
    }
    pick('dock-width','264');
    pick('people-rows',document.querySelector('#people-rows option:default')?.value||'A');
    pick('channel-rows','A');
    return errors;
  })()`);
  assert.deepEqual(peopleFailures, [], 'W26 participant row targets and sample actions');
  // W27 · Same name and stream targets. The library treats a click as a tap.
  assert.equal(await read("document.getElementById('live-tap').value"),'B');
  const checkLive = code=>read(`(() => {
    const list=document.getElementById('channels'),card=document.getElementById('sample-member'),
      tag=list.querySelector('.occupant-live-tag'),name=tag?.closest('.room-member').firstElementChild;
    const pick=(id,value)=>{
      const el=document.getElementById(id);
      el.value=value;
      el.dispatchEvent(new Event('change'));
    };
    ${code}
  })()`);
  const resultLive=()=>checkLive("return [card.matches(':popover-open')?card.dataset.view:'closed',tag.getAttribute('aria-pressed'),name.getAttribute('aria-expanded')]");
  for(const width of [200,232,264,380]){
    for(const trial of ['A','B','C']){
      await checkLive(`pick('dock-width','${width}');pick('live-tap','${trial}');list.scrollIntoView({block:'center'});`);
      await checkLive("name.dispatchEvent(new MouseEvent('click',{bubbles:true,detail:1}));");
      const expected=trial==='A'?['closed','true','false']:[trial==='B'?'profile':'choice','false','true'];
      assert.deepEqual(await resultLive(),expected,'W27 name '+trial);
      if(trial==='C'){
        await read("document.getElementById('sample-person-profile').click()");
        assert.deepEqual(await resultLive(),['profile','false','true']);
      }
      if(trial!=='A')await read("document.getElementById('sample-person-watch').click()");
      assert.deepEqual(await resultLive(),['closed','true','false']);
      await checkLive("name.dispatchEvent(new MouseEvent('click',{bubbles:true,detail:1}));");
      assert.deepEqual(await resultLive(),['profile','true','true'],'W27 already watching');
      await setupKey('Escape',27);
      await checkLive('tag.click()');
      assert.deepEqual(await resultLive(),['closed','false','false']);
      await checkLive('name.focus()');
      await setupKey('Enter',13);
      assert.deepEqual(await resultLive(),['profile','false','true'],'W27 Enter');
      await setupKey('Escape',27);
      assert.equal(await checkLive('return document.activeElement===name'),true,'W27 focus return');
      await setupKey('Tab',9);
      assert.equal(await checkLive('return document.activeElement===tag'),true,'W27 next tab');
      await setupKey('Enter',13);
      assert.deepEqual(await resultLive(),['closed','true','false']);
      await checkLive("tag.click();list.querySelector('.occupant-open').click()");
      assert.equal(await checkLive("return document.getElementById('sample-person-watch').hidden"),true);
      await setupKey('Escape',27);
    }
  }
  await checkLive("pick('dock-width','264');pick('live-tap',document.querySelector('#live-tap option:default')?.value||'A');pick('channel-rows','A');");
  // W28 · Only watchable streams use the chosen action cue. Check the two-stream limit.
  assert.equal(await read("document.getElementById('stream-badge').value"),'A');
  assert.equal(await read("document.getElementById('live-tap').value"),'B');
  for(const w of [200,232,264,380])for(const trial of ['A','B','C']){
    const problems=await checkLive(`
      pick('dock-width','${w}');pick('stream-badge','${trial}');
      const errors=[],tags=[...list.querySelectorAll('.occupant-live-tag')];
      const word={A:'live-word',B:'watch-word',C:'play-word'}['${trial}'];
      const box=n=>n.getBoundingClientRect();
      const names=tags.map(n=>n.closest('.room-member').querySelector('.occupant-name'));
      const before=names.map(n=>box(n).width);
      const verify=(stage,expected)=>{
        tags.forEach((n,i)=>{
          const shown=[...n.children].filter(v=>v.checkVisibility({visibilityProperty:true}));
          const b=box(n),face=shown[0]&&box(shown[0]),mode=expected[i];
          if(shown.length!==1||shown[0].className!==(mode==='ready'?word:'live-word')||
             shown[0].textContent.toLowerCase()!==(mode==='watching'?'stop':mode==='ready'&&word==='watch-word'?'watch':'live')||
             n.getAttribute('aria-pressed')!==(mode==='room'?null:String(mode==='watching'))||
             b.width!==48||b.height!==16||face.left<b.left||face.right>b.right||
             box(names[i]).width!==before[i]||box(n.closest('.room-member')).height!==30)errors.push([stage,i]);
        });
      };
      const [mara,own,max,ari]=tags;
      verify('start',['ready','room','ready','ready']);
      own.click();
      if(!document.getElementById('dock-result').textContent.includes('Your stream'))errors.push('own');
      mara.click();
      verify('one',['watching','room','ready','ready']);
      max.click();
      verify('full',['watching','room','watching','room']);
      ari.click();
      if(!document.getElementById('dock-result').textContent.includes('Stop a stream'))errors.push('limit');
      max.click();
      verify('available',['watching','room','ready','ready']);
      mara.click();
      verify('stopped',['ready','room','ready','ready']);
      return errors;
    `);
    assert.deepEqual(problems,[],'W28 '+trial+' at '+w);
  }
  await checkLive("pick('dock-width','264');pick('channel-rows','A');document.getElementById('stream-badge').selectedIndex=0");
  // W29 · Watched streams remain live when the local viewer stops playback.
  assert.equal(await read("document.getElementById('watched-badge').value"),'C');
  for(const w of [200,232,264,380])for(const trial of ['A','B','C']){
    await checkLive(`pick('dock-width','${w}');pick('watched-badge','${trial}');list.scrollIntoView({block:'center'});`);
    const issues=await checkLive(`
      const errors=[],tags=[...list.querySelectorAll('.occupant-live-tag')];
      const rect=e=>e.getBoundingClientRect();
      const names=tags.map(t=>t.closest('.room-member').querySelector('.occupant-name'));
      const before=names.map(n=>rect(n).width);
      const verify=(stage,states)=>{
        tags.forEach((t,i)=>{
          const current=states[i],playing=current==='playing';
          const word=playing&&'${trial}'==='C'?'eye-word':'live-word';
          const text=playing&&'${trial}'==='B'?'Stop':'LIVE';
          const shown=[...t.children].filter(v=>v.checkVisibility({visibilityProperty:true}));
          const b=rect(t),face=shown[0]&&rect(shown[0]);
          if(shown.length!==1||shown[0].className!==word||shown[0].textContent!==text||
            t.getAttribute('aria-pressed')!==(current==='room'?null:String(playing))||
            playing&&t.getAttribute('aria-label')!=='Stop watching '+names[i].textContent+'’s stream'||
            b.width!==48||b.height!==16||face.left<b.left||face.right>b.right||
            before[i]!==rect(names[i]).width||rect(t.closest('.room-member')).height!==30)errors.push([stage,i]);
        });
      };
      verify('start',['playing','room','ready','ready']);
      tags[2].click();
      verify('two',['playing','room','playing','room']);
      tags[0].click();
      verify('free',['ready','room','playing','ready']);
      tags[2].click();
      verify('none',['ready','room','ready','ready']);
      tag.click();
      verify('again',['playing','room','ready','ready']);
      name.click();
      return errors;
    `);
    assert.deepEqual(issues,[],'W29 '+trial+' at '+w);
    assert.deepEqual(await resultLive(),['profile','true','true']);
    await setupKey('Escape',27);
    await checkLive('tag.focus()');
    await setupKey('Enter',13);
    assert.deepEqual(await resultLive(),['closed','false','false']);
    await setupKey(' ',32);
    assert.deepEqual(await resultLive(),['closed','true','false']);
    assert.equal(await checkLive('return document.activeElement===tag'),true);
  }
  await checkLive("pick('dock-width','264');pick('channel-rows','A');document.getElementById('watched-badge').value='C'");
  // W30 · The viewing limit follows playback and never changes your own share.
  assert.equal(await read("document.getElementById('limit-badge').value"),'BC');
  for(const w of [200,232,264,380])for(const trial of ['A','B','C','BC']){
    await checkLive(`pick('dock-width','${w}');pick('limit-badge','${trial}');list.scrollIntoView({block:'center'});`);
    const issues=await checkLive(`
      const errors=[],tags=[...list.querySelectorAll('.occupant-live-tag')];
      const rect=t=>t.getBoundingClientRect();
      const names=tags.map(t=>t.closest('.room-member').querySelector('.occupant-name'));
      const before=names.map(n=>rect(n).width);
      const verify=(stage,playing,limited)=>{
        tags.forEach((t,i)=>{
          const on=playing.includes(i),blocked=i===limited;
          const word=on?'eye-word':blocked&&'${trial}'.includes('C')?'limit-word':'live-word';
          const shown=[...t.children].filter(v=>v.checkVisibility({visibilityProperty:true}));
          const b=rect(t),face=shown[0]&&rect(shown[0]);
          const label=t.getAttribute('aria-label');
          if(shown.length!==1||shown[0].className!==word||shown[0].textContent!=='LIVE'||
            t.getAttribute('aria-pressed')!==(blocked||i===1?null:String(on))||
            label.includes('Stop a stream')!==blocked||label.includes('Your live stream')!==(i===1)||
            (getComputedStyle(t).backgroundColor==='rgba(0, 0, 0, 0)')!==(blocked&&'${trial}'.includes('B'))||
            b.width!==48||b.height!==16||face.left<b.left||face.right>b.right||
            before[i]!==rect(names[i]).width||rect(t.closest('.room-member')).height!==30)errors.push([stage,i]);
        });
      };
      tags[3].focus();
      verify('limit',[0,2],3);
      if('${trial}'==='BC'&&getComputedStyle(tags[3]).boxShadow==='none')errors.push('missing outline');
      tags[3].click();
      verify('room',[0,2],3);
      tags[0].click();
      tags[3].blur();
      verify('free',[2],-1);
      tags[3].click();
      verify('swap',[2,3],0);
      tags[2].click();
      tags[3].click();
      verify('none',[],-1);
      return errors;
    `);
    assert.deepEqual(issues,[],'W30 '+trial+' at '+w);
  }
  await checkLive("pick('dock-width','264');pick('channel-rows','A');document.getElementById('limit-badge').value='BC'");
  // W31 · Simulate a tap at the viewing limit without touching real playback.
  assert.equal(await read("document.getElementById('limit-action').value"),'C');
  for(const w of [200,232,264,380])for(const trial of ['A','B','C']){
    await checkLive(`pick('dock-width','${w}');pick('limit-action','${trial}')`);
    await read('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(()=>resolve(true))))');
    const info=()=>checkLive(`
      const tip=document.getElementById('sample-limit'),badges=[...list.querySelectorAll('.occupant-live-tag')];
      const b=tip.getBoundingClientRect(),ari=badges[3];
      return {open:tip.matches(':popover-open'),expanded:ari.getAttribute('aria-expanded'),focus:document.activeElement===ari,
        playing:badges.map(t=>t.getAttribute('aria-pressed')),copy:document.getElementById('dock-result').textContent,
        fits:b.left>=7&&b.right<=innerWidth-7&&b.top>=7&&b.bottom<=innerHeight-7&&tip.scrollWidth<=tip.clientWidth,
        controls:[...tip.querySelectorAll('button:not([hidden])')].map(e=>e.offsetHeight)};
    `);
    const start=await info();
    assert.equal(start.open,trial!=='A','W31 '+trial+' at '+w);
    assert.deepEqual(start.playing,['true',null,'true',null]);
    if(trial==='A')assert.match(start.copy,/Open Lounge/);
    else{
      assert.ok(start.fits);
      assert.equal(start.expanded,'true');
      if(trial==='B'){
        assert.equal(start.focus,true);
        assert.match(start.copy,/Mara and Maximilian Hart.*Ari/);
      }else{
        assert.equal(start.controls.length,3);
        assert.ok(start.controls.every(h=>h>=44));
      }
      await setupKey('Escape',27);
      const dismissed=await info();
      assert.equal(dismissed.open,false);
      assert.equal(dismissed.focus,true);
      assert.deepEqual(dismissed.playing,start.playing);
      await setupKey('Enter',13);
      assert.equal((await info()).open,true);
      if(trial==='C'){
        await checkLive("document.querySelector('#sample-limit-choices button').click()");
        assert.deepEqual((await info()).playing,[null,null,'true','true']);
      }else{
        await checkLive('tag.click()');
        assert.deepEqual((await info()).playing,['false',null,'true','false']);
      }
      assert.equal((await info()).open,false);
    }
  }
  await checkLive("pick('dock-width','264');pick('channel-rows','A');document.getElementById('limit-action').value='C'");
  // W32 · Simulated failure after stopping one stream, including stale recovery.
  assert.equal(await read("document.getElementById('switch-failure').value"),'C');
  for(const w of [200,232,264,380])for(const trial of ['A','B','C'])for(const state of ['live','ended','failed']){
    await checkLive(`pick('dock-width','${w}');document.getElementById('switch-previous').value='${state}';
      pick('switch-failure','${trial}')`);
    const status=()=>checkLive(`
      const panel=document.getElementById('sample-limit'),rect=panel.getBoundingClientRect();
      const names=[...list.querySelectorAll('.occupant-live-tag.is-watching')].map(b=>b.closest('.room-member').querySelector('.occupant-name').textContent);
      const resume=panel.querySelector('#sample-limit-choices button');
      return {names,open:panel.matches(':popover-open'),copy:panel.querySelector('p').textContent,
        fits:rect.left>=7&&rect.right<=innerWidth-7&&rect.top>=7&&rect.bottom<=innerHeight-7&&panel.scrollWidth<=panel.clientWidth,
        resume:resume?.textContent||'',height:resume?.offsetHeight||0,focus:document.activeElement?.id};
    `);
    const before=await status();
    assert.ok(before.open&&before.fits,trial+' '+state+' at '+w);
    assert.equal(before.focus,'sample-limit-cancel');
    assert.match(before.copy,/Maximilian Hart/);
    const one=['Maximilian Hart'],two=['Mara','Maximilian Hart'];
    assert.deepEqual(before.names,trial==='C'&&state==='live'?two:one);
    if(state==='ended')assert.match(before.copy,/Mara’s stream ended/);
    if(trial==='C'&&state==='failed')assert.match(before.copy,/Couldn’t reconnect/);
    if(trial==='B'&&state!=='ended'){
      assert.equal(before.resume,'Watch Mara again');
      assert.ok(before.height>=44);
      await checkLive("document.querySelector('#sample-limit-choices button').click()");
      const after=await status();
      assert.deepEqual(after.names,state==='live'?two:one);
      assert.equal(after.open,state==='failed');
      if(state==='failed')assert.match(after.copy,/Couldn’t reconnect/);
    }else assert.equal(before.resume,'');
    if((await status()).open)await setupKey('Escape',27);
    assert.equal((await status()).open,false);
  }
  await checkLive("pick('dock-width','264');pick('channel-rows','A');document.getElementById('switch-failure').value='C';document.getElementById('switch-previous').value='live'");
  // W33 · A late failure cannot undo an intentional stop or restart an old attempt.
  assert.equal(await read("document.getElementById('switch-cancel').value"),'A');
  assert.equal(await read("document.querySelector('#switch-cancel option:checked').defaultSelected"),true);
  assert.deepEqual(await read("[...document.querySelectorAll('.switch-stage:not(.decode-stage) .switch-actions button:not([hidden])')].map(b=>b.textContent)"),['Cancel']);
  for(const width of [320,480,728,1240]){
    await resize(width);
    const issues=await read(`(() => {
      const stage=document.querySelector('.switch-stage'),errors=[];
      const run=setupSwitchTrial(stage),cancel=stage.querySelector('.switch-cancel'),back=stage.querySelector('.switch-back');
      const status=stage.querySelector('.switch-result');
      for(const variant of ['A','B','C'])for(const state of ['live','ended','failed']){
        const stale=run(variant,state);
        const fail=run(variant,state);
        stale();
        if(stage.dataset.view!=='Ari'||stage.scrollWidth>stage.clientWidth||
          cancel.hidden!==(variant==='B'&&state!=='ended')||back.hidden!==(variant==='A'||state==='ended'))
          errors.push([variant,state,'start']);
        for(const btn of [cancel,back].filter(b=>!b.hidden)){
          const late=run(variant,state);
          if(btn.offsetHeight<44||btn.offsetWidth<44)errors.push([variant,state,'size']);
          btn.click();
          const result=status.textContent;
          late();
          const restored=btn===back&&state==='live';
          if(stage.dataset.view!==(restored?'Mara':'single')||result!==status.textContent||
             !result.includes('Stopped connecting')||!stage.contains(document.activeElement))
             errors.push([variant,state,'stop']);
        }
        const current=run(variant,state);
        fail();
        current();
        current();
        if(stage.dataset.view!==(state==='live'?'Mara':'single')||!status.textContent.includes('Couldn’t connect'))errors.push([variant,state,'failure']);
      }
      document.getElementById('restart-switch').click();
      return errors;
    })()`);
    assert.deepEqual(issues,[],'W33 at '+width);
  }
  // W34 · Unsupported video is distinct from cancellation and a playable warning.
  assert.deepEqual(await read(`[document.getElementById('decode-trial').value,
    document.querySelector('.decode-stage').dataset.view,
    document.querySelector('.decode-stage .switch-result').textContent]`),
    ['B','Mara','This device can’t play Ari’s stream. No AV1 decoder. You’re watching Mara again.']);
  for(const width of [320,480,728,1240]){
    await resize(width);
    const issues=await read(`(() => {
      const stage=document.querySelector('.decode-stage'),errors=[];
      const trial=document.getElementById('decode-trial'),state=document.getElementById('decode-state');
      const reset=document.getElementById('restart-decode'),copy=stage.querySelector('.switch-result');
      const leave=stage.querySelector('.decode-return'),watch=stage.querySelector('.decode-watch');
      for(const variant of ['A','B','C'])for(const previous of ['before','early','live','ended','failed','cancelled']){
        trial.value=variant;
        state.value=previous;
        reset.focus({preventScroll:true});
        reset.click();
        const expected=['before','early'].includes(previous)?'Mara':previous==='cancelled'?'single':
          variant==='B'?(previous==='live'?'Mara':'single'):'unsupported';
        const visible=stage.querySelectorAll('.switch-tile')[1].offsetHeight>0;
        if(visible!==(expected!=='single')||stage.dataset.view!==expected||stage.scrollWidth>stage.clientWidth||document.activeElement!==reset||
           leave.hidden!==(expected!=='unsupported')||watch.hidden!==(expected!=='unsupported'||variant!=='C'||previous==='ended'))
          errors.push([variant,previous,'initial']);
        if(previous==='cancelled'&&copy.textContent.includes('decoder'))errors.push('late result');
        if(variant==='B'&&previous==='failed'&&!copy.textContent.includes('reconnect'))errors.push('retry');
        for(const btn of [leave,watch]){
          reset.click();
          if(btn.hidden)continue;
          if(btn.offsetHeight<44||btn.offsetWidth<44)errors.push([variant,previous,'size']);
          btn.focus({preventScroll:true});
          btn.click();
          const restored=btn===watch&&previous==='live';
          if(stage.dataset.view!==(restored?'Mara':'single')||!document.activeElement.matches('.decode-stage .switch-tile')||
            stage.querySelector('.switch-tile').hidden)errors.push([variant,previous,'focus or action']);
        }
      }
      trial.value='B';state.value='live';reset.click();
      return errors;
    })()`);
    assert.deepEqual(issues,[],'W34 at '+width);
  }
  // W35 · Quality choices and cancellation precede the stop. Never switch to a stale rendition.
  assert.equal(await read("document.getElementById('quality-trial').value"),'B');
  for(const w of [200,232,264,380])for(const trial of ['A','B','C'])for(const source of ['1080p','720p','expired']){
    const start=()=>checkLive(`pick('dock-width','${w}');document.getElementById('quality-source').value='${source}';
      pick('quality-trial','${trial}')`);
    const status=()=>checkLive(`
      const panel=document.getElementById('sample-limit'),rect=panel.getBoundingClientRect();
      return {names:[...list.querySelectorAll('.occupant-live-tag.is-watching')].map(b=>b.closest('.room-member').querySelector('.occupant-name').textContent),
        open:panel.matches(':popover-open'),title:panel.querySelector('b').textContent,
        label:document.getElementById('dock-result').textContent,focus:document.activeElement?.id,
        fits:rect.left>=7&&rect.right<=innerWidth-7&&rect.top>=7&&rect.bottom<=innerHeight-7&&panel.scrollWidth<=panel.clientWidth,
        actions:[...panel.querySelectorAll('button:not([hidden])')].map(b=>[b.textContent,b.offsetHeight])};
    `);
    const old=['Mara','Maximilian Hart'],next=['Maximilian Hart','Ari'];
    await start();
    if(trial==='B'){
      const prompt=await status();
      assert.deepEqual(prompt.names,old);
      assert.ok(prompt.open&&prompt.fits&&prompt.actions.every(([,h])=>h>=44));
      assert.equal(prompt.focus,'sample-limit-cancel');
      assert.deepEqual(prompt.actions.map(([s])=>s),['Watch at '+(source==='expired'?'1080p':source),'Watch in 4K','Cancel']);
      await setupKey('Escape',27);
      assert.deepEqual((await status()).names,old);
      assert.equal((await status()).open,false);
      await start();
      await checkLive("document.querySelector('#sample-limit-choices button:last-child').click()");
      assert.deepEqual((await status()).names,next);
      assert.match((await status()).label,/Ari at 4K/);
      await start();
      await checkLive("document.querySelector('#sample-limit-choices button').click()");
    }
    const result=await status();
    if(source==='expired'&&trial!=='C'){
      assert.deepEqual(result.names,old);
      if(trial==='A')assert.match(result.title,/no longer available/);
      else{
        assert.match(result.title,/may stutter/);
        assert.deepEqual(result.actions.map(([s])=>s),['Watch in 4K','Cancel']);
        assert.match(await read("document.querySelector('#sample-limit .quality-reason').textContent"),/1080p is no longer available/);
      }
      await setupKey('Escape',27);
    }else{
      assert.deepEqual(result.names,next);
      assert.equal(result.open,false);
      assert.ok(result.label.includes('Ari at '+(trial==='C'?'4K':source)));
    }
  }
  await checkLive("pick('dock-width','264');pick('channel-rows','A');document.getElementById('quality-trial').value='B';document.getElementById('quality-source').value='1080p'");
  // W36 · A playable stream with no lower resolution.
  assert.equal(await read("document.getElementById('only-4k').value"),'B');
  const only4kState=()=>checkLive(`
    const panel=document.getElementById('sample-limit'),rect=panel.getBoundingClientRect();
    const actions=[...panel.querySelectorAll('button:not([hidden])')];
    return {names:[...list.querySelectorAll('.occupant-live-tag.is-watching')].map(b=>b.closest('.room-member').querySelector('.occupant-name').textContent),
      open:panel.matches(':popover-open'),copy:document.getElementById('sample-limit-copy').textContent,
      result:document.getElementById('dock-result').textContent,focus:document.activeElement?.id,
      fits:rect.left>=7&&rect.right<=innerWidth-7&&rect.top>=7&&rect.bottom<=innerHeight-7&&panel.scrollWidth<=panel.clientWidth,
      controls:actions.map(b=>b.textContent),targets:actions.every((b,i)=>b.offsetHeight>=44&&b.offsetWidth>=44&&
        (!i||b.getBoundingClientRect().top-actions[i-1].getBoundingClientRect().bottom>=7.5))};
  `);
  for(const w of [200,232,264,380])for(const trial of ['A','B','C']){
    const start=()=>checkLive(`pick('dock-width','${w}');pick('only-4k','${trial}')`);
    const old=['Mara','Maximilian Hart'];
    await start();
    if(trial!=='A'){
      const prompt=await only4kState();
      assert.deepEqual(prompt.names,old);
      assert.ok(prompt.open&&prompt.fits&&prompt.targets);
      assert.equal(prompt.focus,'sample-limit-cancel');
      assert.deepEqual(prompt.controls,trial==='B'?['Watch in 4K','Cancel']:['Watch in 4K','Check again','Cancel']);
      if(trial==='C'){
        await checkLive("document.querySelector('#sample-limit-choices button:last-child').click()");
        const again=await only4kState();
        assert.match(again.copy,/Still only 4K/);
        assert.deepEqual(again.names,old);
        assert.ok(again.open&&again.fits&&again.targets);
      }
      await setupKey('Escape',27);
      assert.deepEqual((await only4kState()).names,old);
      assert.equal((await only4kState()).open,false);
      await start();
      await checkLive("document.querySelector('#sample-limit-choices button').click()");
    }
    const result=await only4kState();
    assert.deepEqual(result.names,['Maximilian Hart','Ari']);
    assert.equal(result.open,false);
    assert.match(result.result,/Ari at 4K/);
  }
  await checkLive("pick('dock-width','264');pick('channel-rows','A');document.getElementById('only-4k').value='B'");
  // W37 · Neither existing button may move when a new resolution arrives.
  assert.equal(await read("document.getElementById('late-quality').value"),'B');
  assert.equal(await read("document.getElementById('only-4k').value"),'B');
  const lateRects=()=>checkLive(`
    const panel=document.getElementById('sample-limit');
    return [panel.getBoundingClientRect().bottom,...[...panel.querySelectorAll('button:not([hidden])')].slice(-2).flatMap(el=>{
      const r=el.getBoundingClientRect();return [r.x,r.y,r.width,r.height];
    })];
  `);
  const signalQuality=()=>checkLive("document.getElementById('sample-limit').dispatchEvent(new Event('sample-resolution-ready'))");
  const firstQuality=()=>checkLive("document.querySelector('#sample-limit-choices button:not([hidden])').click()");
  for(const w of [200,232,264,380])for(const trial of ['A','B','C']){
    const start=source=>checkLive(`pick('dock-width','${w}');document.getElementById('late-source').value='${source}';pick('late-quality','${trial}')`);
    await start('ready');
    const before=await lateRects();
    assert.deepEqual((await only4kState()).controls,['Watch in 4K','Cancel']);
    await signalQuality();
    const prompt=await only4kState(),after=await lateRects();
    assert.ok(prompt.open&&prompt.fits&&prompt.targets);
    assert.deepEqual(prompt.names,['Mara','Maximilian Hart']);
    assert.equal(prompt.focus,'sample-limit-cancel');
    assert.ok(before.every((v,i)=>Math.abs(v-after[i])<=.5),'W37 moved a control at '+w+' '+trial);
    assert.deepEqual(prompt.controls,[...({A:[],B:['Watch at 1080p'],C:['1080p ready · Show options']})[trial],'Watch in 4K','Cancel']);
    assert.equal(await read("document.getElementById('quality-update').textContent"),trial==='A'?'':'1080p is now ready.');
    await setupKey('Escape',27);
    assert.deepEqual((await only4kState()).names,['Mara','Maximilian Hart']);
    if(trial==='A'){
      await checkLive("document.activeElement.click()");
      await firstQuality();
      assert.equal((await only4kState()).controls[0],'Watch at 1080p');
      await setupKey('Escape',27);
      continue;
    }
    for(const source of ['ready','expired']){
      await start(source);
      await signalQuality();
      if(trial==='C')await firstQuality();
      assert.deepEqual((await only4kState()).controls,['Watch at 1080p','Watch in 4K','Cancel']);
      await firstQuality();
      const result=await only4kState();
      if(source==='ready'){
        assert.deepEqual(result.names,['Maximilian Hart','Ari']);
        assert.match(result.result,/Ari at 1080p/);
      }else{
        assert.deepEqual(result.names,['Mara','Maximilian Hart']);
        assert.deepEqual(result.controls,['Watch in 4K','Cancel']);
        assert.match(await read("document.querySelector('#sample-limit .quality-reason').textContent"),/1080p is no longer available/);
        await setupKey('Escape',27);
      }
    }
  }
  await checkLive("pick('dock-width','264');pick('channel-rows','A');document.getElementById('late-quality').value='B';document.getElementById('late-source').value='ready'");
  // W38 · Check both an original offer and one added while the chooser was open.
  assert.equal(await read("document.getElementById('expired-quality').value"),'B');
  const startExpiry=async(w,trial,source,late=false)=>{
    await checkLive(`pick('dock-width','${w}');document.getElementById('expired-source').value='${source}';
      document.getElementById('expired-quality').value='${trial}';
      if(${late}){document.getElementById('late-source').value='expired';pick('late-quality','B')}
      else document.getElementById('try-expired').click();`);
    if(late)await signalQuality();
  };
  const expectedOld=['Mara','Maximilian Hart'];
  for(const w of [200,232,264,380])for(const trial of ['A','B','C']){
    await startExpiry(w,trial,'ready');
    const before=await lateRects();
    await firstQuality();
    const prompt=await only4kState(),after=await lateRects();
    assert.ok(prompt.open&&prompt.fits&&prompt.targets);
    assert.deepEqual(prompt.names,expectedOld);
    assert.equal(prompt.focus,'sample-limit-cancel');
    assert.deepEqual(prompt.controls,trial==='A'?['Dismiss']:trial==='B'?['Watch in 4K','Cancel']:['1080p unavailable','Watch in 4K','Cancel']);
    assert.equal(await read("document.querySelectorAll('#sample-limit .btn-accent').length"),0);
    assert.match(await read("document.getElementById('quality-update').textContent"),/1080p is no longer available/);
    if(trial!=='A'){
      assert.ok(before.every((v,i)=>Math.abs(v-after[i])<=.5),'W38 moved a button at '+w+' '+trial);
      assert.match(await read("document.getElementById('sample-limit-title').textContent"),/may stutter/);
    }
    await setupKey('Escape',27);
    assert.deepEqual((await only4kState()).names,expectedOld);
    assert.ok(!(await only4kState()).open);
    if(trial==='A')continue;
    for(const source of ['ready','ended']){
      await startExpiry(w,trial,source,true);
      await firstQuality();
      await checkLive("document.querySelector('#sample-limit-choices button:last-child').click()");
      const result=await only4kState();
      if(source==='ready'){
        assert.deepEqual(result.names,['Maximilian Hart','Ari']);
        assert.match(result.result,/Ari at 4K/);
      }else{
        assert.deepEqual(result.names,expectedOld);
        assert.deepEqual(result.controls,['Dismiss']);
        await setupKey('Escape',27);
      }
    }
  }
  await checkLive("pick('dock-width','264');pick('channel-rows','A');for(const id of ['late-source','expired-quality','expired-source','quality-source'])document.getElementById(id).selectedIndex=id==='expired-quality'?1:0");
  // W39 · Compare the action strip with the server, Members and caption centres.
  assert.equal(await read("document.getElementById('header-trial').value"),'B');
  await resize(1240);
  const headerIssues=await read(`(()=>{
    const el=id=>document.getElementById(id),frame=el('header-touch').querySelector('.ht-frame'),errors=[];
    const rect=n=>n.getBoundingClientRect(),middle=r=>r.y+r.height/2;
    const set=(id,value)=>{el(id).value=value;el(id).dispatchEvent(new Event('change'))};
    for(const scene of ['compact','small','below','boundary','regular','wide'])for(const trial of ['A','B','C']){
      set('header-size',scene);set('header-trial',trial);
      const group=frame.querySelector('.ht-actions'),buttons=Array.from(group.children),cap=frame.querySelector('.ht-caption');
      const box=rect(frame),key=scene+' '+trial;
      if(box.height!==134||frame.scrollWidth>box.width+.5)errors.push(key+' overflow');
      const expected=['compact','small','below'].includes(scene)?3:5;
      const labelled=expected===5&&!(trial==='B'&&scene==='boundary'); // W40 keeps the icon through 559 px.
      if(buttons.length!==expected||!!frame.querySelector('.ht-frame-search')!==labelled)errors.push(key+' Search');
      for(const row of frame.querySelectorAll('.ht-bar,.ht-caption'))if(Math.abs(middle(rect(row))-box.top-26)>.5)errors.push(key+' centres');
      const name=frame.querySelector('.ht-name');
      if(rect(name).right>rect(group).left||rect(name).width<100)errors.push(key+' name');
      buttons.forEach((button,i)=>{
        const r=rect(button),face=rect(button.firstElementChild),size=trial==='A'?30:44;
        if(r.height!==size||r.width<size||face.height!==30||Math.abs(middle(r)-box.y-25.5)>.5||Math.abs(middle(face)-middle(r))>.5)errors.push(key+' target');
        if(i&&trial!=='A'&&Math.abs(r.left-rect(buttons[i-1]).right-(trial==='B'?0:8))>.5)errors.push(key+' gap');
        if(cap&&r.right>rect(cap).left-8)errors.push(key+' caption');
      });
    }
    el('header-touch-mode').checked=false;set('header-trial','C');
    if(rect(frame.querySelector('.ht-actions button')).height!==30)errors.push('fine pointer');
    el('header-touch-mode').checked=true;set('header-size','compact');el('header-trial').value='B';
    el('header-trial').dispatchEvent(new Event('change'));
    return errors;
  })()`);
  assert.deepEqual(headerIssues,[]);
  // W40 · Compare the transition at fixed usable widths, including the caption reserve.
  assert.equal(await read("document.getElementById('header-expansion').value"),'B');
  const expansionIssues=await read(`(()=>{
    const root=document.getElementById('header-touch'),frame=root.querySelector('.ht-frame'),errors=[];
    const pick=(id,value)=>{const s=document.getElementById(id);s.value=value;s.dispatchEvent(new Event('change'))};
    const rect=n=>n.getBoundingClientRect();
    const search=()=>frame.querySelector('[data-key=search]');
    const widths={below:519,boundary:520,win520:520,winFree520:520,middle:540,last:559,both:560,winFree560:560,over:561,larger:600,target651:651,target652:652};
    for(const trial of ['A','B','C']){
      pick('header-expansion',trial);
      search().focus({preventScroll:true});
      for(const [scene,w] of Object.entries(widths)){
        pick('header-size',scene);
        const key=trial+' '+scene,field=search(),name=frame.querySelector('.ht-name');
        const icons=[...frame.querySelectorAll('.ht-actions button')],cap=frame.querySelector('.ht-caption');
        const labelled=w>=(trial==='B'?560:520),fold=w<(trial==='C'?560:520);
        const expectedWidth=labelled?Math.min(210,Math.max(120,w-(trial==='A'?402:442))):44;
        if(field!==document.activeElement||field.getAttribute('aria-label')!=='Search messages')errors.push(key+' focus');
        if(!!field.textContent!==labelled||rect(field).width!==expectedWidth)errors.push(key+' label');
        if(icons.map(b=>b.dataset.key).join()!==(fold?'users,search,more':'thread,pin,bell,users,search'))errors.push(key+' order');
        // W43 trades title space for dragging on Windows. The name still opens in full.
        if(trial!=='A'&&name.clientWidth<name.scrollWidth&&
           !(cap&&frame.dataset.drag==='B'&&name.closest('.ht-read')&&frame.querySelector('.ht-chat .ht-free').offsetWidth>=44))errors.push(key+' clipped name');
        if(rect(name).right>rect(icons[0]).left)errors.push(key+' overlap');
        icons.forEach((b,i)=>{
          const r=rect(b);
          if(r.width<44||r.height!==44||Math.abs(r.y+22-rect(frame).y-25.5)>.5)errors.push(key+' size');
          if(i&&Math.abs(r.left-rect(icons[i-1]).right)>.5)errors.push(key+' gap');
          if(cap&&r.right>rect(cap).left-8)errors.push(key+' caption');
        });
      }
    }
    pick('header-expansion','B');pick('header-size','below');
    frame.querySelector('[data-key=more]').focus({preventScroll:true});pick('header-size','boundary');
    if(document.activeElement.dataset.key!=='thread')errors.push('More focus');
    pick('header-size','below');
    if(document.activeElement.dataset.key!=='more')errors.push('Threads focus');
    pick('header-expansion','B');pick('header-size','compact');
    return errors;
  })()`);
  assert.deepEqual(expansionIssues,[]);
  // W41 · Keep the topic separate from the toolbar and the channel name.
  assert.equal(await read("document.getElementById('header-topic').value"),'B');
  for(const trial of ['A','B','C'])for(const long of [true,false]){
    const topicReport=await read(`(()=>{
      const el=id=>document.getElementById(id),frame=el('header-touch').querySelector('.ht-frame'),errors=[];
      const pick=(id,v)=>{el(id).value=v;el(id).dispatchEvent(new Event('change'))};
      const rect=n=>n.getBoundingClientRect();
      const positions=new Map();
      const sizes=['below','boundary','last','both','larger','edge649','edge650','target651','target652','regular','peek','preview','wide','complete'];
      const trial='${trial}',long=${long};
      for(const copy of [0,1]){
        el('header-long').checked=long;
        el('header-copy').selectedIndex=copy;
        pick('header-topic',trial);
        frame.querySelector('[data-key=search]').focus({preventScroll:true});
        let seen=false;
        for(const size of [...sizes,'winFree785']){
          pick('header-size',size);
          const topic=frame.querySelector('.ht-topic'),name=frame.querySelector('.ht-name'),strip=frame.querySelector('.ht-actions');
          const search=strip.querySelector('[data-key=search]'),cap=frame.querySelector('.ht-caption');
          const chat=frame.querySelector('.ht-chat'),width=chat.clientWidth;
          const visible=!!topic&&!topic.classList.contains('ht-offscreen');
          const reserve=frame.dataset.drag==='B'?36:0;
          const room=Math.round(rect(strip).left-rect(name).right-29-reserve);
          const key=[trial,long,copy,size].join(' ');
          if(document.activeElement!==search||(name.clientWidth<name.scrollWidth&&!(reserve&&name.closest('.ht-read'))))errors.push(key+' name or focus');
          if(cap&&rect(search).right>rect(cap).left-8)errors.push(key+' caption');
          if(!!topic!==(copy!==4)||topic&&topic.textContent!==el('header-copy').value)errors.push(key+' text');
          if(trial==='A'&&visible!==(width>=650&&copy!==4))errors.push(key+' fixed');
          if(trial!=='A'){
            if(visible&&width<560)errors.push(key+' too early');
            if(size!=='winFree785'&&seen&&!visible)errors.push(key+' disappeared');
            const fits=topic&&topic.firstElementChild.offsetWidth<=room;
            if(width>=560&&topic&&(fits||trial==='B'&&room>=96)&&!visible)errors.push(key+' missing');
            if(long&&copy===0&&['regular','preview','complete'].includes(size)&&visible!==(size==='complete'||trial==='B'&&size==='preview'))errors.push(key+' preview');
          }
          seen||=visible;
          if(visible){
            if(Math.abs(rect(topic).top+rect(topic).height/2-rect(frame).top-25.5)>.5||rect(topic).right>rect(strip).left-7.5)errors.push(key+' alignment');
            if(topic.scrollWidth>topic.clientWidth&&(trial==='C'||trial==='B'&&room<96))errors.push(key+' clipped');
          }
          const x=rect(strip).x-rect(chat).x;
          if(positions.has(size)&&Math.abs(positions.get(size)-x)>.5)errors.push(key+' shift');
          positions.set(size,x);
        }
      }
      el('header-long').checked=true;el('header-copy').selectedIndex=0;
      pick('header-topic','B');pick('header-size','compact');
      return errors;
    })()`);
    assert.deepEqual(topicReport,[]);
  }
  // W42 · The disclosure must stay clear of the action strip and leave the name on its centre line.
  assert.equal(await read("document.getElementById('header-access').value"),'C');
  const accessCheck=await read(`(()=>{
    const el=id=>document.getElementById(id),frame=el('header-touch').querySelector('.ht-frame'),errors=[];
    const pick=(id,v)=>{el(id).value=v;el(id).dispatchEvent(new Event('change'))};
    const rect=n=>n.getBoundingClientRect();
    const stripX=new Map();
    for(const trial of ['A','B','C']){
      pick('header-access',trial);
      for(const size of ['compact','regular','text95','text96','preview','winFree785']){
        pick('header-size',size);
        const b=frame.querySelector('.ht-read'),strip=frame.querySelector('.ht-actions'),name=frame.querySelector('.ht-name');
        const text=frame.querySelector('.ht-topic'),shown=!text.classList.contains('ht-offscreen');
        const key=trial+' '+size;
        const box=rect(b),x=rect(strip).left-rect(frame).left;
        if(stripX.has(size)&&Math.abs(stripX.get(size)-x)>.5)errors.push(key+' moved');
        stripX.set(size,x);
        if(box.width<44||box.height!==44||box.right>rect(strip).left-7.5)errors.push(key+' hit area');
        if(Math.abs(box.y+22-rect(frame).top-25.5)>.5||Math.abs(rect(name).left-rect(frame.querySelector('.ht-chat')).left-42)>.5)errors.push(key+' alignment');
        if((trial==='A'&&!shown)!==!!b.querySelector('.ht-name+svg'))errors.push(key+' cue');
        if(['text95','text96','preview'].includes(size)&&shown!==(size!=='text95'&&trial!=='B'))errors.push(key+' topic');
        if(shown&&text.clientWidth-12<96&&text.scrollWidth>text.clientWidth)errors.push(key+' short preview');
        b.click();
        const card=el('header-details');
        if(!card.matches(':popover-open')||b.getAttribute('aria-expanded')!=='true'||document.activeElement!==b||card.lastChild.textContent!==el('header-copy').value)errors.push(key+' disclosure');
        b.click();
        if(card.matches(':popover-open')||b.getAttribute('aria-expanded')!=='false')errors.push(key+' dismiss');
      }
      el('header-copy').selectedIndex=4;pick('header-size','regular');
      if(frame.querySelector('.ht-read'))errors.push(trial+' no topic');
      el('header-copy').selectedIndex=0;
    }
    pick('header-access','C');pick('header-size','compact');
    return errors;
  })()`);
  assert.deepEqual(accessCheck,[]);
  // W43 · Measure clear space without assuming that a browser can move the native window.
  assert.equal(await read("document.getElementById('header-mark-align').value"),'B');
  assert.equal(await read("document.getElementById('header-drag').value"),'B');
  const dragReport=await read(`(()=>{
    // Replay the original sidebar geometry before the W48 icon adjustment.
    document.getElementById('header-mark-align').value='off';
    document.getElementById('header-mark').checked=false;
    const el=id=>document.getElementById(id),frame=el('header-touch').querySelector('.ht-frame'),errors=[];
    const pick=(id,v)=>{el(id).value=v;el(id).dispatchEvent(new Event('change'))};
    const rect=n=>n.getBoundingClientRect(),at=s=>frame.querySelector(s);
    const baseline=new Map();
    const serverTrial=el('header-server-trial').value;
    el('header-server-trial').value='A'; // W43 compared the original sidebar gap.
    for(const trial of ['A','B','C']){
      pick('header-drag',trial);
      for(const size of ['compact','winTopic','winEdge','winFit','winFree785']){
        for(const long of [true,false]){
          el('header-long').checked=long;
          el('header-server').checked=!long;
          pick('header-size',size);
          const title=at('.ht-read'),actions=at('.ht-actions'),topic=at('.ht-topic'),name=at('.ht-name');
          const shown=!topic.classList.contains('ht-offscreen'),server=at('.ht-server'),invite=at('.ht-invite');
          const key=size+' '+long,id=trial+' '+key;
          const [side,chat]=[...frame.querySelectorAll('.ht-free')].map(rect);
          if(Math.abs(rect(server).right-side.left)>.5||Math.abs(side.right-rect(invite).left)>.5||
            Math.abs(rect(title).right-chat.left)>.5||Math.abs(chat.right-rect(actions).left)>.5)errors.push(id+' overlap');
          if(chat.width<(trial==='B'?43.5:7.5)||side.width<(trial==='C'?43.5:7.5))errors.push(id+' gap');
          for(const node of frame.querySelectorAll('.ht-bar button,.ht-free,.ht-caption,.ht-name,.ht-members small')){
            const r=rect(node);
            if(Math.abs(r.y+r.height/2-rect(frame).y-25.5)>.5)errors.push(id+' centre');
          }
          if(rect(actions).right>rect(at('.ht-caption')).left-8||frame.scrollWidth>frame.clientWidth)errors.push(id+' caption');
          if(shown&&topic.clientWidth-12<96&&topic.scrollWidth>topic.clientWidth)errors.push(id+' preview');
          if(long&&['winTopic','winEdge','winFit'].includes(size)&&shown!==(trial!=='B'||size==='winFit'))errors.push(id+' threshold');
          const x=rect(actions).left-rect(frame).left;
          if(trial==='A')baseline.set(key,{shown,x,n:name.clientWidth});
          const a=baseline.get(key);
          if(Math.abs(a.x-x)>.5||trial==='C'&&(shown!==a.shown||a.n!==name.clientWidth))errors.push(id+' shift');
          if(rect(title).height!==44||rect(server).width<44||Math.abs(rect(server).left-rect(at('.ht-side')).left-8)>.5)errors.push(id+' alignment');
        }
      }
    }
    el('header-long').checked=true;el('header-server').checked=false;pick('header-size','preview');
    if(at('.ht-chat .ht-free'))errors.push('web');
    pick('header-size','compact');el('header-touch-mode').checked=false;pick('header-size','compact');
    if(at('.ht-free'))errors.push('fine pointer');
    el('header-server-trial').value=serverTrial;
    el('header-touch-mode').checked=true;pick('header-drag','B');
    return errors;
  })()`);
  assert.deepEqual(dragReport,[]);
  // W44 · Actual hit boxes, compact faces and the W43 gap in the same frame.
  assert.equal(await read("document.getElementById('header-server-trial').value"),'B');
  assert.equal(await read("document.getElementById('header-name-fit').value"),'C');
  const serverReport=await read(`(()=>{
    const el=id=>document.getElementById(id),frame=el('header-touch').querySelector('.ht-frame'),errors=[];
    const pick=(id,v)=>{el(id).value=v;el(id).dispatchEvent(new Event('change'))};
    const r=n=>n.getBoundingClientRect(),at=s=>frame.querySelector(s),baseline=new Map();
    for(const trial of ['A','B','C']){
      pick('header-server-trial',trial);
      for(const size of ['compact','sideMin','sideWeb']){
        for(const icon of [false,true])for(const invite of [true,false]){
          el('header-mark').checked=icon;el('header-invite').checked=invite;el('header-server').checked=true;
          pick('header-size',size);
          const bar=r(at('.ht-server-bar')),server=r(at('.ht-server')),face=r(at('.ht-server-face'));
          const name=r(at('.ht-server-name')),action=at('.ht-invite'),gap=at('.ht-chat .ht-free');
          const key=[size,icon,invite].join(' '),id=trial+' '+key,compact=trial==='A';
          if(!!action!==invite||server.height!==(compact?32:44)||face.height!==32||server.width<44)errors.push(id+' size');
          if(Math.abs(server.left-bar.left-8)>.5||Math.abs(r(at('.ht-server-face').firstChild).left-bar.left-16)>.5)errors.push(id+' inset');
          if(!invite&&Math.abs(bar.right-server.right-(compact?10:4))>.5)errors.push(id+' hidden');
          if(invite){
            const b=r(action),c=r(action.firstChild);
            if(b.width!==(compact?30:44)||b.height!==b.width||c.width!==30||c.height!==30)errors.push(id+' Invite size');
            if(Math.abs(bar.right-b.right-(compact?10:4))>.5||Math.abs(bar.right-c.right-10)>.5||Math.abs(b.left-server.right-(trial==='B'?0:8))>.5)errors.push(id+' gap');
          }
          const available=face.width-38-(icon?26:0);
          if(compact)baseline.set(key,available);
          if(Math.abs(available-baseline.get(key)+(invite&&trial==='C'?8:0))>.5)errors.push(id+' text');
          if(size==='sideWeb'?!!gap:!gap||r(gap).width<43.5)errors.push(id+' drag');
          for(const node of frame.querySelectorAll('.ht-server-bar button,.ht-server-face,.ht-actions button,.ht-caption,.ht-name,.ht-members small')){
            const box=r(node);
            if(Math.abs(box.y+box.height/2-bar.y-25.5)>.5)errors.push(id+' vertical');
          }
        }
      }
    }
    el('header-server').checked=false;el('header-mark').checked=false;el('header-invite').checked=true;
    pick('header-size','compact');pick('header-server-trial','B');
    el('header-name-fit').value='C';
    return errors;
  })()`);
  assert.deepEqual(serverReport,[]);
  // W45 · Measure the name before clipping, including the two different thresholds.
  assert.equal(await read("document.getElementById('header-name-fit').value"),'C');
  const nameReport=await read(`(()=>{
    const el=id=>document.getElementById(id),frame=el('header-touch').querySelector('.ht-frame'),errors=[],rows=[];
    const pick=(id,v)=>{el(id).value=v;el(id).dispatchEvent(new Event('change'))};
    const at=s=>frame.querySelector(s),r=node=>node.getBoundingClientRect();
    for(const trial of ['A','B','C']){
      el('header-mark-align').value='off'; pick('header-name-fit',trial);
      for(const size of ['sideMin','side215','side216','side231','compact','regular','sideMax','sideWeb']){
        for(const icon of [false,true])for(const allowed of [true,false]){
          el('header-mark').checked=icon;el('header-invite').checked=allowed;
          pick('header-size',size);
          const bar=r(at('.ht-server-bar')),pane=bar.width,server=at('.ht-server'),face=r(at('.ht-server-face'));
          const mark=!!at('.ht-server-face i'),invite=at('.ht-invite'),name=at('.ht-server-name');
          const space=face.width-38-(mark?26:0),key=[trial,size,icon,allowed].join(' ');
          if(mark!==(icon&&!(trial==='C'&&pane<232))||!!invite!==(allowed&&!(trial==='B'&&icon&&pane<216)))errors.push(key+' visibility');
          if(Math.abs(space-(pane-(invite?94:56)-(mark?26:0)))>.5||r(name).width>space+.5)errors.push(key+' space');
          if(bar.height!==52||r(server).height!==44||face.height!==32||r(server).left-bar.left!==8)errors.push(key+' bar');
          if(invite&&(r(invite).width!==44||r(invite).height!==44||r(invite).left!==r(server).right))errors.push(key+' seam');
          if(bar.right-r(invite||server).right!==4)errors.push(key+' edge');
          for(const node of frame.querySelectorAll('.ht-server-face,.ht-actions button,.ht-caption,.ht-name,.ht-members small')){
            const box=r(node);
            if(Math.abs(box.y+box.height/2-bar.y-25.5)>.5)errors.push(key+' vertical');
          }
          if(size!=='sideWeb'&&r(at('.ht-chat .ht-free')).width<43.5)errors.push(key+' drag');
          server.click();
          const menu=el('header-server-menu'),heading=menu.firstChild;
          if(!menu.matches(':popover-open')||heading.textContent!==name.textContent||heading.scrollWidth>heading.clientWidth||menu.querySelector('[data-key="invite"]').hidden===allowed)errors.push(key+' menu');
          menu.lastChild.click();
          if(document.activeElement!==server||server.getAttribute('aria-expanded')!=='false')errors.push(key+' return');
          rows.push({trial,size,pane,icon,allowed,mark,invite:!!invite,space,clipped:name.scrollWidth>name.clientWidth});
        }
      }
    }
    pick('header-name-fit','B');pick('header-size','side216');at('.ht-invite').focus();
    pick('header-size','side215');
    if(document.activeElement!==at('.ht-server'))errors.push('lost Invite focus');
    el('header-touch-mode').checked=false;pick('header-size','sideMin');
    if(at('.ht-server-bar'))errors.push('fine pointer');
    el('header-touch-mode').checked=true;el('header-server').checked=false;el('header-mark').checked=false;
    el('header-mark-align').value='B';el('header-mark').checked=true;
    el('header-name-fit').value='C';pick('header-size','compact');
    return {errors,rows};
  })()`);
  assert.deepEqual(nameReport.errors,[]);

  // W46 · Check the visible centre and the boundary with the scrollable list separately.
  assert.equal(await read("document.getElementById('header-jump').value"),'B');
  const jumpReport=await read(`(()=>{
    const el=id=>document.getElementById(id),frame=el('header-touch').querySelector('.ht-frame'),errors=[],rows=[];
    const pick=(id,v)=>{el(id).value=v;el(id).dispatchEvent(new Event('change'))};
    const at=s=>frame.querySelector(s),r=s=>at(s).getBoundingClientRect();
    for(const trial of ['A','B','C']){
      pick('header-jump',trial);
      for(const size of ['sideMin','side231','compact','regular','sideMax','sideWeb','query997']){
        for(const hint of [false,true])for(const scrolled of [false,true]){
          el('header-hint').checked=hint;el('header-scrolled').checked=scrolled;
          pick('header-size',size);
          const bar=r('.ht-server-bar'),face=r('.ht-jump'),button=r('.ht-jump-button'),list=r('.ht-list'),key=[trial,size,hint,scrolled].join(' ');
          const top=trial==='A'?62:trial==='B'?54:56;
          const check=(v,expected,label)=>{if(Math.abs(v-expected)>.5)errors.push([key,label,v,expected])};
          check(button.top-bar.top,top,'top');
          check(button.height,trial==='A'?32:44,'target');
          check(face.height,trial==='C'?44:32,'face');
          check(face.left-bar.left,8,'start');check(bar.right-button.right,8,'end');
          check(r('.ht-jump svg').left-bar.left,16,'icon');check(r('.ht-jump span').left-bar.left,40,'label');
          check(list.top-bar.top,trial==='C'?100:98,'clip');
          if(button.bottom>list.top+.5||button.top<bar.bottom||(!hint&&at('.ht-jump small')))errors.push(key+' clearance');
          check(r('.ht-list button').top-bar.top,scrolled?88:104,'first channel');
          for(const node of frame.querySelectorAll('.ht-jump,.ht-jump svg,.ht-jump small,.ht-jump span,.ht-online,.ht-msg,.ht-query')){
            const b=node.getBoundingClientRect();check(b.y+b.height/2-bar.y,78,node.className+' centre');
          }
          if(size==='query997'&&(!at('.ht-query')||frame.offsetWidth!==997))errors.push(key+' results');
          const text=at('.ht-jump span');
          if(text.scrollWidth>text.clientWidth)errors.push(key+' label');
          rows.push({trial,size,hint,scrolled,width:bar.width,target:button.height,face:face.height,top,clip:list.top-bar.top,label:text.clientWidth,truncated:text.scrollWidth>text.clientWidth});
        }
      }
    }
    el('header-hint').checked=false;el('header-scrolled').checked=false;
    at('.ht-jump-button').focus();el('header-touch-mode').checked=false;pick('header-size','compact');
    if(r('.ht-jump-button').height!==32||document.activeElement!==at('.ht-jump-button'))errors.push('fine pointer');
    el('header-touch-mode').checked=true;pick('header-size','compact');
    if(document.activeElement!==at('.ht-jump-button'))errors.push('touch focus');
    pick('header-jump','B');
    return {errors,rows};
  })()`);
  assert.deepEqual(jumpReport.errors,[]);

  // W47 · Exercise the label and shortcut together with both primary pointer types.
  assert.equal(await read("document.getElementById('header-hint-fit').value"),'B');
  for(const trial of ['A','B','C']){
    const hintReport=await read(`(()=>{
      const el=id=>document.getElementById(id),frame=el('header-touch').querySelector('.ht-frame'),errors=[],rows=[];
      const pick=(id,v)=>{el(id).value=v;el(id).dispatchEvent(new Event('change'))};
      const at=s=>frame.querySelector(s),rect=s=>at(s).getBoundingClientRect();
      const trial='${trial}',full='Search or jump to…',short='Jump to…';
      pick('header-hint-fit',trial);
      at('.ht-jump-button').focus({preventScroll:true});
      for(const touch of [true,false]){
        el('header-touch-mode').checked=touch;
        for(const binding of ['Control+K','Alt+J','Control+Shift+K','']){
          el('header-binding').value=binding;
          for(const size of ['sideMin','side215','side216','side231','compact','regular','sideMax','sideWeb','query997']){
            el('header-hint').checked=true;
            pick('header-size',size);
            const button=at('.ht-jump-button'),label=at('.ht-jump span'),hint=at('.ht-jump small'),bar=rect('.ht-side');
            const face=rect('.ht-jump'),target=rect('.ht-jump-button'),width=bar.width,clipped=label.scrollWidth>label.clientWidth;
            const key=[trial,size,binding,touch].join(' ');
            if(button!==document.activeElement||button.getAttribute('aria-keyshortcuts')!==(binding||null)||button.getAttribute('aria-label')!=='Search or jump to a channel, person or action')errors.push(key+' semantics');
            if(target.height!==(touch?44:32)||face.height!==32||Math.abs(face.top+16-bar.top-78)>.5||Math.abs(rect('.ht-jump span').left-bar.left-40)>.5||target.bottom>rect('.ht-list').top)errors.push(key+' geometry');
            if(hint&&(hint.textContent!==binding.replace('Control','Ctrl').replaceAll('+',' ')||hint.getAttribute('aria-hidden')!=='true'||hint.getBoundingClientRect().right>face.right||hint.scrollWidth>hint.clientWidth))errors.push(key+' chip');
            if(!binding&&hint||trial==='A'&&!!binding!==!!hint||trial!=='A'&&clipped)errors.push(key+' fit');
            const expectedShort=trial==='C'&&!!hint&&label.textContent===short;
            if(!expectedShort&&label.textContent!==full)errors.push(key+' label');
            if(width===380&&binding&&(!hint||expectedShort))errors.push(key+' wide');
            if(width===200&&binding==='Control+K'&&(trial==='A'?!clipped:trial==='B'?!!hint:!expectedShort))errors.push(key+' narrow');
            if(width===200&&binding==='Control+Shift+K'&&trial!=='A'&&hint)errors.push(key+' long');
            rows.push({trial,touch,binding,size,width,label:label.textContent,clipped,space:label.clientWidth,hint:hint?.textContent||''});
          }
        }
        el('header-hint').checked=false;el('header-binding').value='Control+K';pick('header-size','compact');
        if(at('.ht-jump small')||at('.ht-jump span').textContent!==full||at('.ht-jump-button').getAttribute('aria-keyshortcuts')!=='Control+K')errors.push('preference');
      }
      el('header-touch-mode').checked=true;el('header-hint-fit').value='B';pick('header-size','compact');
      return {errors,rows};
    })()`);
    assert.deepEqual(hintReport.errors,[]);
  }

  // W48 · Only the image and the title start may move within the header.
  assert.equal(await read("document.getElementById('header-mark-align').value"),'B');
  for(const touch of [true,false]){
    const markReport=await read(`(()=>{
      const el=id=>document.getElementById(id),frame=el('header-touch').querySelector('.ht-frame'),errors=[],rows=[],baseline=new Map();
      const pick=(id,v)=>{el(id).value=v;el(id).dispatchEvent(new Event('change'))};
      const at=s=>frame.querySelector(s),rect=s=>at(s).getBoundingClientRect();
      const touch=${touch};
      el('header-touch-mode').checked=touch;
      for(const trial of ['A','B','C']){
        pick('header-mark-align',trial);
        for(const size of ['sideMin','side231','compact','regular','sideMax','sideWeb','query997']){
          for(const icon of [true,false])for(const invite of [true,false]){
            el('header-mark').checked=icon;el('header-invite').checked=invite;el('header-server').checked=true;
            pick('header-size',size);
            const side=rect('.ht-server-bar'),title=rect('.ht-server-name'),key=[size,icon,invite].join(' ');
            const show=icon&&(!touch||side.width>=232),mark=at('.ht-server-face img'),menu=rect('.ht-server');
            const check=(v,expected,n)=>{if(Math.abs(v-expected)>.5)errors.push([trial,key,n,v,expected])};
            if(!!mark!==show||!!at('.ht-invite')!==invite)errors.push([trial,key,'visibility']);
            check(title.left-side.left,show?(trial==='A'?42:40):16,'title');
            check(title.top+title.height/2-side.top,25.5,'title centre');
            check(menu.height,touch?44:32,'menu');check(menu.left-side.left,8,'start');
            if(mark){
              const b=mark.getBoundingClientRect();
              check(b.width,trial==='C'?16:20,'icon');check(b.height,b.width,'square');
              check(b.left+b.width/2-side.left,trial==='A'?26:24,'icon centre');
              check(title.left-b.right,trial==='C'?8:6,'gap');
              check(b.top+b.height/2-side.top,25.5,'vertical');
            }
            check(rect('.ht-server svg').left-title.right,6,'chevron');
            check(rect('.ht-jump span').left-side.left,40,'Jump text');
            check(rect('.ht-list svg').left-side.left,16,'channel icon');
            const range=document.createRange();range.selectNodeContents(at('.ht-list button').lastChild);
            check(range.getBoundingClientRect().left-side.left,40,'channel text');
            const fixed=[menu.left,menu.right,rect('.ht-actions').left,rect('.ht-jump').top];
            if(trial==='A')baseline.set(key,fixed);
            fixed.forEach((value,i)=>check(value,baseline.get(key)[i],'moved'));
            if(invite)check(rect('.ht-invite').left-menu.right,touch?0:8,'Invite');
            if(touch&&size!=='sideWeb'&&rect('.ht-chat .ht-free').width<43.5)errors.push(key+' drag');
            rows.push({trial,touch,size,width:side.width,icon,invite,shown:!!mark,nameStart:title.left-side.left,nameWidth:title.width});
          }
        }
      }
      el('header-touch-mode').checked=true;el('header-invite').checked=true;el('header-server').checked=false;
      el('header-mark').checked=false;el('header-axes').checked=false;el('header-guides').checked=true;
      el('header-mark-align').value='B';el('header-mark').checked=true;pick('header-size','compact');
      return {errors,rows};
    })()`);
    assert.deepEqual(markReport.errors,[]);
  }

  // W49 · Compare the room text and the nested avatar against the same pane edge.
  assert.equal(await read("document.getElementById('people-indent').value"),'B','W49 default');
  const indentReport=await read(`(()=>{
    const el=id=>document.getElementById(id),list=el('channels'),errors=[],rows=[];
    const pick=(id,value)=>{el(id).value=value;el(id).dispatchEvent(new Event('change'))};
    const rect=node=>node.getBoundingClientRect();
    const initial=el('people-indent').value;
    // Hold the original W49 trailing icon fixed across the three indentation trials.
    const mute=el('people-mute').value;
    const wide=el('people-mute-wide').value;
    el('people-mute-wide').value='A';
    el('people-mute').value='A';
    el('show-people').click();
    list.scrollIntoView({block:'center'});
    el('people-guide').click();
    const person=list.querySelectorAll('.room-member')[3],badge=person.querySelector('.occupant-live-tag');
    for(const width of [200,231,232,264,380]){
      pick('dock-width',String(width));
      for(const [size,height] of [['B',30],['A',28]]){
        pick('people-rows',size);
        badge.focus({preventScroll:true});
        let base;
        for(const [trial,avatar,name] of [['A',38,66],['B',40,68],['C',14,40]]){
          pick('people-indent',trial);
          const origin=rect(list).left,row=rect(person),room=person.closest('.live-room');
          const a=rect(person.querySelector('.avatar')),n=rect(person.querySelector('.occupant-name'));
          const b=rect(badge),m=rect(person.querySelector('.occupant-muted-icon')),r=rect(room.querySelector('.channel-name'));
          const guide=getComputedStyle(room,'::after');
          const entry={width,height,trial,room:r.left-origin,avatar:a.left-origin,name:n.left-origin,
            space:n.width,badge:b.left-origin,mute:m.left-origin};
          rows.push(entry);
          base??=entry;
          const bad=reason=>errors.push([width,size,trial,reason]);
          const near=(v,w)=>Math.abs(v-w)<=.5;
          if(!near(entry.room,40)||!near(entry.avatar,avatar)||!near(entry.name,name)||
            !near(rect(room).left-origin+parseFloat(guide.left),40))bad('columns');
          if(row.height!==height||a.width!==20||a.height!==20||b.height!==16||
             !near(a.top+10,row.top+height/2)||!near(b.top+8,a.top+10))bad('centres');
          if(entry.badge!==base.badge||entry.mute!==base.mute||n.right>m.left||n.width<=0||
            (trial==='B'&&n.width<base.space-2.5))bad('name space');
          if(document.activeElement!==badge)bad('focus');
        }
      }
    }
    el('people-guide').click();
    pick('people-indent',initial);
    el('people-mute').value=mute;
    el('people-mute-wide').value=wide;
    pick('dock-width','264');
    pick('people-rows','B');
    pick('channel-rows','A');
    return {errors,rows};
  })()`);
  assert.deepEqual(indentReport.errors,[],'W49 nested voice participants');

  // W50 · Check the narrowest combination of a name, mic state and LIVE.
  assert.equal(await read("document.getElementById('people-mute').value"),'C','W50 default');
  const muteReport=await read(`(()=>{
    const el=id=>document.getElementById(id),list=el('channels'),errors=[],rows=[];
    const pick=(id,value)=>{el(id).value=value;el(id).dispatchEvent(new Event('change'))};
    const rect=node=>node.getBoundingClientRect();
    const initial=el('people-mute').value;
    const wide=el('people-mute-wide').value;
    el('people-mute-wide').value='A'; // Original W50 comparison above 231 px.
    el('show-people').click();
    list.scrollIntoView({block:'center'});
    const person=list.querySelectorAll('.room-member')[3],badge=person.querySelector('.occupant-live-tag');
    for(const width of [200,216,231,232,264,380]){
      pick('dock-width',String(width));
      for(const [size,height] of [['B',30],['A',28]]){
        pick('people-rows',size);
        badge.focus({preventScroll:true});
        let base;
        for(const trial of ['A','B','C']){
          pick('people-mute',trial);
          const origin=rect(list).left,row=rect(person),room=person.closest('.live-room');
          const a=rect(person.querySelector('.avatar')),n=rect(person.querySelector('.occupant-name'));
          const b=rect(badge),m=rect(person.querySelector('.occupant-muted-icon')),r=rect(room.querySelector('.channel-name'));
          const narrow=width<232;
          const entry={width,height,trial,room:r.left-origin,avatar:a.left-origin,name:n.left-origin,
            space:n.width,badge:b.left-origin,mute:m.left-origin};
          rows.push(entry);
          base??=entry;
          const bad=reason=>errors.push([width,size,trial,reason]);
          const near=(v,w)=>Math.abs(v-w)<=.5;
          if(!near(entry.room,40)||!near(entry.avatar,40)||!near(entry.name,68))bad('columns');
          if(row.height!==height||a.width!==20||a.height!==20||b.height!==16||
             !near(a.top+10,row.top+height/2)||!near(b.top+8,a.top+10))bad('centres');
          if(entry.badge!==base.badge||n.right>b.left-7.5||n.width<=0)bad('target separation');
          if(document.activeElement!==badge)bad('focus');
          if(!person.querySelector('button').getAttribute('aria-label').includes('Maximilian Hart, muted'))bad('accessible name');
          const moved=narrow&&trial!=='A';
          if(!near(n.width,base.space+(moved?18:0)))bad('name space');
          if(!near(entry.mute,moved?(trial==='B'?51:17):entry.badge-18)||
            !near(m.width,moved&&trial==='B'?12:14)||m.top<row.top||m.bottom>row.bottom)bad('mic');
          const other=list.querySelectorAll('.room-member')[4];
          const otherMic=rect(other.querySelector('.occupant-muted-icon'));
          if(moved&&!near(m.left,otherMic.left))bad('mic consistency');
          // Check each edge away from the mouse button's rounded corners.
          const x=b.left+b.width/2,y=b.top+b.height/2;
          const hits=(px,py)=>badge.contains(document.elementFromPoint(px,py));
          const half=(size==='B'?height:b.height)/2;
          if(!hits(b.right+(size==='B'?6:-1),y)||!hits(x,y+half-1)||!hits(x,y-half+1)||
             hits(x,y+half+1)||hits(x,y-half-1))bad('LIVE hit area');
        }
      }
    }
    pick('people-mute',initial);
    el('people-mute-wide').value=wide;
    pick('dock-width','264');
    pick('people-rows','B');
    pick('channel-rows','A');
    return {errors,rows};
  })()`);
  assert.deepEqual(muteReport.errors,[],'W50 muted participants');

  // W51 · The mute column and the width available beside LIVE as the sidebar grows.
  assert.equal(await read("document.getElementById('people-mute-wide').value"),'B','W51 default');
  const wideMic=await read(`(()=>{
    const el=id=>document.getElementById(id),list=el('channels'),errors=[],rows=[];
    const pick=(id,value)=>{el(id).value=value;el(id).dispatchEvent(new Event('change'))};
    const rect=node=>node.getBoundingClientRect();
    const initial=el('people-mute-wide').value;
    el('show-people').click();
    list.scrollIntoView({block:'center'});
    const people=list.querySelectorAll('.room-member'),person=people[3],other=people[4];
    const badge=person.querySelector('.occupant-live-tag'),name=person.querySelector('.occupant-name');
    for(const [size,height] of [['B',30],['A',28]]){
      pick('people-rows',size);
      for(const trial of ['A','B','C']){
        pick('people-mute-wide',trial);
        badge.focus({preventScroll:true});
        let previous=0;
        for(const width of [200,216,231,232,233,249,263,264,380]){
          pick('dock-width',String(width));
          const left=rect(list).left,row=rect(person),n=rect(name),b=rect(badge);
          const avatar=rect(person.querySelector('.avatar'));
          const mic=rect(person.querySelector('.occupant-muted-icon')),solo=rect(other.querySelector('.occupant-muted-icon'));
          const leading=width<232||trial==='B'||(trial==='C'&&width<264);
          const near=(a,b)=>Math.abs(a-b)<=.5;
          const bad=why=>errors.push([size,trial,width,why]);
          rows.push({width,height,trial,micCentre:mic.left+7-left,soloCentre:solo.left+7-left,space:n.width,badge:b.left-left});
          if(!near(avatar.left-left,40)||!near(n.left-left,68)||row.height!==height)bad('W49');
          if(mic.width!==14||solo.width!==14||!near(mic.top+7,row.top+height/2)||
            !near(mic.left+7,leading?left+24:b.left-11)||!near(solo.left+7,leading?left+24:b.right-7))bad('mic');
          if(!near(n.width,width-(leading?151:169))||(trial==='B'&&n.width<previous))bad('name');
          if(b.width!==48||b.height!==16||!near(b.left-left,width-75)||document.activeElement!==badge)bad('LIVE or focus');
          previous=n.width;
        }
      }
    }
    pick('people-mute-wide',initial);
    pick('dock-width','264');
    pick('people-rows','B');
    pick('channel-rows','A');
    return {errors,rows};
  })()`);
  assert.deepEqual(wideMic.errors,[],'W51 mute position across widths');

  // W52 · Compare moderator marks without changing the existing profile and LIVE targets.
  assert.equal(await read("document.getElementById('people-moderator').value"),'A','W52 default');
  const moderatorRows=await read(`(()=>{
    const el=id=>document.getElementById(id),list=el('channels'),errors=[],rows=[];
    const pick=(id,value)=>{el(id).value=value;el(id).dispatchEvent(new Event('change'))};
    const rect=node=>node.getBoundingClientRect();
    const near=(a,b)=>Math.abs(a-b)<=.5;
    const initial=el('people-moderator').value;
    el('show-people').click();
    list.scrollIntoView({block:'center'});
    const people=list.querySelector('.room-members').children;
    const tag=people[3].querySelector('.occupant-live-tag');
    for(const width of [200,231,232,264,380]){
      pick('dock-width',String(width));
      for(const [size,height] of [['B',30],['A',28]]){
        pick('people-rows',size);
        tag.focus({preventScroll:true});
        for(const trial of ['A','B','C']){
          pick('people-moderator',trial);
          const origin=rect(list).left,b=rect(tag);
          const bad=reason=>errors.push([trial,width,height,reason]);
          if(!near(b.left-origin,width-75)||b.width!==48||b.height!==16||document.activeElement!==tag)bad('badge');
          if(!near(rect(people[1].querySelector('.occupant-muted-icon')).left-origin,17))bad('self mute');
          for(const i of [3,4]){
            const person=people[i],row=rect(person),live=i===3;
            const a=rect(person.querySelector('.avatar')),n=rect(person.querySelector('.occupant-name'));
            const mark=person.querySelector('.server-muted-mark'),lead=rect(mark.firstElementChild),shield=rect(mark.lastElementChild);
            rows.push({width,height,trial,live,lead:lead.left-origin,shield:shield.left-origin,shieldWidth:shield.width,space:n.width});
            if(!near(lead.left-origin+lead.width/2,24)||!near(lead.top+lead.height/2,row.top+height/2)||
               !near(a.left-origin,40)||!near(n.left-origin,68)||row.height!==height)bad('alignment');
            if(lead.width!==14||shield.width!==(trial==='A'?9:14)||shield.top<row.top||shield.bottom>row.bottom)bad('shield');
            if(trial==='C'?(shield.left<n.right+7.5||live&&shield.right>b.left-3.5):shield.right>a.left-3.5)bad('clearance');
            if(live&&!near(n.width,width-(trial==='C'?169:151)))bad('name');
            if(mark.title!=='Muted by a moderator'||!person.querySelector('button').getAttribute('aria-label').includes('muted by a moderator')||
              person.querySelectorAll('button').length!==(live?2:1))bad('access');
          }
        }
      }
    }
    pick('people-moderator',initial);
    pick('dock-width','264');
    pick('people-rows','B');
    pick('channel-rows','A');
    return {errors,rows};
  })()`);
  assert.deepEqual(moderatorRows.errors,[],'W52 moderator mute');

  // W53 · Unknown mic status, separate from a reported mute and moderator mute.
  assert.equal(await read("document.getElementById('people-no-mic').value"),'B','W53 default');
  const unknownMic=await read(`(()=>{
    const el=id=>document.getElementById(id),list=el('channels'),errors=[],rows=[];
    const pick=(id,value)=>{el(id).value=value;el(id).dispatchEvent(new Event('change'))};
    const rect=node=>node.getBoundingClientRect(),near=(a,b)=>Math.abs(a-b)<=.5;
    el('show-people').click();
    const people=list.querySelector('.room-members').children;
    const ari=people[5],open=ari.querySelector('.occupant-open');
    if(ari.dataset.noMic!=='B'||ari.querySelector('.occupant-nomic'))errors.push('unknown mic must start blank');
    for(const width of [200,231,232,264,380]){
      pick('dock-width',String(width));
      for(const [size,height] of [['B',30],['A',28]]){
        pick('people-rows',size);
        open.focus({preventScroll:true});
        for(const trial of ['A','B','C']){
          pick('people-no-mic',trial);
          const origin=rect(list).left,row=rect(ari),name=rect(ari.querySelector('.occupant-name'));
          const bad=reason=>errors.push([trial,width,height,reason]);
          const mark=ari.querySelector('.occupant-nomic'),icon=mark&&rect(mark);
          const symbol=mark?.querySelector('use').getAttribute('href')||null;
          rows.push({width,height,trial,symbol,centre:icon&&icon.left-origin+icon.width/2,name:name.left-origin,space:name.width});
          if(symbol!==({A:'#i-micoff',B:null,C:'#i-minus'})[trial])bad('mark');
          if(icon&&(!near(icon.left-origin+icon.width/2,24)||!near(icon.top+icon.height/2,row.top+height/2)||
              icon.width!==14||mark.title!=='Mic status unknown'))bad('position');
          if(row.height!==height||!near(rect(ari.querySelector('.avatar')).left-origin,40)||!near(name.left-origin,68))bad('alignment');
          if(document.activeElement!==open||ari.querySelectorAll('button').length!==1||
             open.getAttribute('aria-label')!=='Ari, mic status unknown, open profile')bad('access');
          if(!people[1].querySelector('.occupant-muted-icon')||!people[3].querySelector('.sm-shield')||
             !near(rect(people[3].querySelector('.occupant-live-tag')).left-origin,width-75))bad('other rows');
        }
      }
    }
    pick('people-no-mic','off');
    if(ari.querySelector('.occupant-nomic')||open.getAttribute('aria-label')!=='Ari, open profile')errors.push('reset');
    el('show-no-mic').click();
    if(ari.dataset.noMic!=='B'||ari.querySelector('.occupant-nomic'))errors.push('restore blank');
    pick('dock-width','264');
    pick('people-rows','B');
    pick('channel-rows','A');
    return {errors,rows};
  })()`);
  assert.deepEqual(unknownMic.errors,[],'W53 mic status');

  // W54 · Your own Listen only row, with the selected W52 and W53 examples alongside.
  assert.equal(await read("document.getElementById('people-listener').value"),'C','W54 default');
  const listenerRows=await read(`(()=>{
    const el=id=>document.getElementById(id),list=el('channels'),errors=[],rows=[];
    const pick=(id,value)=>{el(id).value=value;el(id).dispatchEvent(new Event('change'))};
    const rect=node=>node.getBoundingClientRect(),near=(a,b)=>Math.abs(a-b)<=.5;
    el('show-people').click();
    for(const width of [200,231,232,264,380]){
      pick('dock-width',String(width));
      for(const [size,height] of [['B',30],['A',28]]){
        pick('people-rows',size);
        for(const live of [false,true]){
          populatePeopleTrial(list,live?'self':'call');
          const me=list.querySelector('.room-member[data-self]'),open=me.querySelector('.occupant-open');
          open.focus({preventScroll:true});
          const space=rect(me.querySelector('.occupant-name')).width;
          for(const trial of ['A','B','C']){
            pick('people-listener',trial);
            const origin=rect(list).left,row=rect(me),name=rect(me.querySelector('.occupant-name'));
            const bad=reason=>errors.push([trial,width,height,live,reason]);
            const mark=me.querySelector('.listener-mark'),icon=mark&&rect(mark);
            const symbol=mark?.querySelector('use').getAttribute('href')||null;
            rows.push({width,height,trial,live,symbol,centre:icon&&icon.left-origin+icon.width/2,name:name.left-origin,space:name.width});
            if(symbol!==({A:null,B:'#i-micoff',C:'#i-head'})[trial])bad('mark');
            if(icon&&(!near(icon.left-origin+icon.width/2,24)||!near(icon.top+icon.height/2,row.top+height/2)||
                icon.width!==14||mark.title!==open.title||mark.querySelector('svg').getAttribute('aria-hidden')!=='true'))bad('position');
            if(row.height!==height||!near(rect(me.querySelector('.avatar')).left-origin,40)||!near(name.left-origin,68)||
               !near(name.width,space))bad('alignment');
            if(document.activeElement!==open||me.querySelectorAll('button').length!==(live?2:1)||
               open.getAttribute('aria-label')!=='Jamie (you), listening only, mic off, open profile')bad('access');
            if(el('sample-listen-actions').hidden||!list.querySelector('.sm-shield')||
               !list.querySelector('[data-no-mic=B]')||list.querySelector('.occupant-nomic'))bad('related states');
            if(live&&!near(rect(me.querySelector('.occupant-live-tag')).left-origin,width-75))bad('LIVE');
          }
          pick('latency-state','call');
          if(me.querySelector('.listener-mark')||open.title||open.getAttribute('aria-label')!=='Jamie (you), open profile')errors.push('exit');
        }
      }
    }
    pick('people-listener','off');
    el('show-listener').click();
    if(list.querySelector('.listener-mark use')?.getAttribute('href')!=='#i-head')errors.push('restore headphones');
    pick('latency-state','call');
    pick('dock-width','264');
    pick('people-rows','B');
    pick('channel-rows','A');
    return {errors,rows};
  })()`);
  assert.deepEqual(listenerRows.errors,[],'W54 Listen only');

  // W55 · A video publisher outside the call and a voice participant with no mute report.
  assert.equal(await read("document.getElementById('people-share-only').value"),'B','W55 default');
  const shareOnlyRows=await read(`(()=>{
    const el=id=>document.getElementById(id),list=el('channels'),errors=[],rows=[];
    const pick=(id,value)=>{el(id).value=value;el(id).dispatchEvent(new Event('change'))};
    const rect=node=>node.getBoundingClientRect(),near=(a,b)=>Math.abs(a-b)<=.5;
    pick('people-share-only','A');
    const riley=list.querySelector('[data-share-only]'),room=riley.closest('.live-room');
    const open=riley.querySelector('.occupant-open'),tag=riley.querySelector('.occupant-live-tag');
    const ari=room.querySelector('[data-no-mic]');
    for(const width of [200,231,232,264,380]){
      pick('dock-width',String(width));
      for(const [size,height] of [['B',30],['A',28]]){
        pick('people-rows',size);
        open.focus({preventScroll:true});
        for(const trial of ['A','B','C']){
          pick('people-share-only',trial);
          const origin=rect(list).left,row=rect(riley),name=rect(riley.querySelector('.occupant-name'));
          const bad=reason=>errors.push([trial,width,height,reason]);
          const mark=riley.querySelector('.share-only-mark'),icon=mark&&rect(mark);
          const heading=room.querySelector('.share-only-heading'),extra=row.top-rect(ari).bottom;
          rows.push({width,height,trial,extra,centre:icon&&icon.left-origin+icon.width/2,name:name.left-origin,space:name.width});
          if(!!icon!==(trial==='B')||!!heading!==(trial==='C')||!near(extra,trial==='C'?height:0))bad('variant');
          if(icon&&(!near(icon.left-origin+icon.width/2,24)||!near(icon.top+icon.height/2,row.top+height/2)||
             icon.width!==14||mark.querySelector('use').getAttribute('href')!=='#i-monitor'))bad('monitor');
          if(row.height!==height||!near(rect(riley.querySelector('.avatar')).left-origin,40)||!near(name.left-origin,68)||
             !near(name.width,width-151)||!near(rect(tag).left-origin,width-75)||rect(tag).width!==48)bad('alignment');
          if(document.activeElement!==open||riley.querySelectorAll('button').length!==2||
             open.getAttribute('aria-label')!=='Riley Bennett, streaming without joining the call, open profile')bad('access');
          if(room.querySelector('.channel-meta').textContent!=='6'||room.querySelectorAll('.room-member').length!==7||
             riley.nextElementSibling||!ari.querySelector('.occupant-live-tag')||ari.querySelector('.share-only-mark')||
             !room.querySelector('.listener-mark use[href="#i-head"]'))bad('membership');
        }
      }
    }
    pick('people-share-only','off');
    if(list.querySelector('[data-share-only],.share-only-heading'))errors.push('reset');
    el('show-share-only').click();
    if(!list.querySelector('[data-share-only=B] .share-only-mark use[href="#i-monitor"]'))errors.push('restore monitor');
    pick('people-share-only','off');
    pick('latency-state','call');
    pick('dock-width','264');
    pick('people-rows','B');
    pick('channel-rows','A');
    return {errors,rows};
  })()`);
  assert.deepEqual(shareOnlyRows.errors,[],'W55 stream-only participants');

  // W56 · Member activity and room counts alongside W55's sidebar.
  assert.equal(await read("document.getElementById('member-placement').value"),'C','W56 default');
  assert.equal(await read("document.getElementById('member-mute').value"),'A','W58 default');
  await resize(1240);
  const placements=await read(`(()=>{
    const el=id=>document.getElementById('member-'+id),root=el('streams'),errors=[],rows=[];
    const pick=(id,v)=>{const node=el(id);if(typeof v==='boolean')node.checked=v;else node.value=v;node.dispatchEvent(new Event('change',{bubbles:true}))};
    const side=root.querySelector('.ma-side'),pane=root.querySelector('.ma-members');
    const rect=n=>n.getBoundingClientRect(),near=(a,b)=>Math.abs(a-b)<=.5;
    for(const width of [200,248,480])for(const cap of [false,true])for(const long of [false,true]){
      pick('width',width);pick('cap',cap);pick('long',long);
      for(const trial of ['base','A','B','C']){
        pick('placement',trial);
        const bad=reason=>errors.push([width,cap,long,trial,reason]);
        const person=pane.querySelector('[data-riley]'),origin=rect(pane),name=rect(person.lastElementChild);
        const activity=person.querySelector('.member-activity'),monitor=activity?.querySelector('svg');
        const groups=[...pane.querySelectorAll('h3')],heading=person.parentElement.firstElementChild;
        const line=activity?.querySelector('.ma-line');
        rows.push({width,cap,long,trial,top:rect(person).top-origin.top,group:heading.textContent,space:line?.clientWidth,full:line?.scrollWidth});
        if(pane.querySelectorAll('.member').length!==9||pane.querySelectorAll('[data-riley]').length!==1||
           side.querySelector('.ma-room small').textContent!=='6'||groups[0].dataset.count!==(trial==='B'?'6 in voice':'6'))bad('count');
        if(heading!==groups[trial==='B'?0:1]||groups.length!==(trial==='C'?3:2)||
           trial==='C'&&heading.textContent!=='Streaming only'||trial==='A'&&heading.textContent!=='Online')bad('group');
        if(!near(rect(groups[0]).top+rect(groups[0]).height/2,rect(side.querySelector('.ma-jump')).top+16)||
           !near(rect(person.querySelector('.avatar')).left-origin.left,16)||!near(name.left-origin.left,58)||
           rect(person).height!==44||pane.scrollWidth>width||origin.width!==width)bad('alignment');
        if((trial==='base')!==!activity||person.querySelector('button')||person.lastElementChild.textContent!=='Riley Bennett')bad('target');
        if(activity&&(!near(rect(activity).left-origin.left,58)||!near(rect(monitor).width,12)||
           monitor.querySelector('use').getAttribute('href')!=='#i-monitor'||!person.getAttribute('aria-label').includes('without joining the call')))bad('activity');
        if(cap&&rect(pane.querySelector('.ma-cap')).left<rect(pane.querySelector('.ma-title').firstElementChild).right)bad('caption');
      }
    }
    pick('width',248);pick('cap',false);pick('long',false);pick('placement','C');
    return {errors,rows};
  })()`);
  assert.deepEqual(placements.errors,[],'W56 activity across panes');

  // W58 · A confirmed mute and a broadcast in the same voice channel.
  const mutedStreams=await read(`(()=>{
    const el=id=>document.getElementById('member-'+id),root=el('streams'),errors=[],rows=[];
    const pick=(id,v)=>{const node=el(id);if(typeof v==='boolean')node.checked=v;else node.value=v;node.dispatchEvent(new Event('change',{bubbles:true}))};
    const side=root.querySelector('.ma-side'),pane=root.querySelector('.ma-members');
    const rect=n=>n.getBoundingClientRect(),near=(a,b)=>Math.abs(a-b)<=.5;
    for(const width of [200,248,320,480])for(const cap of [false,true])for(const long of [false,true]){
      pick('width',width);pick('cap',cap);pick('long',long);
      for(const trial of ['base','A','B','C']){
        pick('mute',trial);
        const bad=reason=>errors.push([width,cap,long,trial,reason]);
        const groups=[...pane.querySelectorAll('h3')],origin=rect(pane),room=long?'Lounge for Friday design reviews':'Lounge';
        if(side.querySelectorAll('.ma-room').length!==1||side.querySelector('.ma-room span').textContent!==room||
           side.querySelector('.ma-room small').textContent!=='6'||pane.querySelectorAll('.member').length!==9||
           groups.map(g=>g.dataset.count).join()!=='6,1,2'||groups[0].textContent!=='In '+room||
           groups[1].textContent!=='Streaming only'||!pane.querySelector('[data-riley] use[href="#i-monitor"]'))bad('groups');
        if(!near(rect(groups[0]).top+26,rect(side.querySelector('.ma-jump')).top+16)||
           pane.scrollWidth>width||origin.width!==width||pane.querySelectorAll('[data-mute]').length!==2)bad('layout');
        if(cap&&rect(pane.querySelector('.ma-cap')).left<rect(pane.querySelector('.ma-title').firstElementChild).right)bad('caption');
        for(const [mark,name] of [['micoff','Mara'],['moderator','Maximilian Hart']]){
          const selector='[data-mute="'+mark+'"]',person=pane.querySelector(selector),sidebar=side.querySelector(selector);
          const line=person.querySelector('.ma-line'),activity=person.querySelector('.member-activity');
          const icon=activity.querySelector('svg'),status=mark==='moderator'?'Muted by a moderator':'Muted';
          if(person.parentElement.firstElementChild!==groups[0]||person.lastElementChild.textContent!==name||
             !sidebar.querySelector('b')||!sidebar.querySelector('use[href="#i-micoff"]')||
             sidebar.querySelector('.ma-line').textContent!==name)bad('same participant');
          if(person.getAttribute('aria-label')!==name+', Streaming in '+room+(['base','A'].includes(trial)?'':' · '+status)||
             (trial==='A'&&person.title!=='Streaming in '+room)||line.textContent!==(trial==='C'?'Streaming · muted':trial==='B'?'Streaming · '+room:'Streaming in '+room))bad('copy');
          if(!near(rect(person.querySelector('.avatar')).left-origin.left,16)||!near(rect(person.lastElementChild).left-origin.left,58)||
             !near(rect(activity).left-origin.left,58)||rect(person).height!==44||person.querySelector('button')||
             !long&&line.scrollWidth>line.clientWidth)bad('alignment');
          if(!!icon!==(trial==='B')||icon&&(!near(rect(icon).width,12)||!icon.querySelector('use[href="#i-micoff"]')||
             !near(rect(icon).top+6,rect(line).top+rect(line).height/2)||
             !!activity.querySelector('use[href="#i-shield"]')!==(mark==='moderator')))bad('mute mark');
          rows.push({width,cap,long,trial,name,height:rect(person).height,shown:line.clientWidth,full:line.scrollWidth});
        }
        if(pane.querySelectorAll('.member use[href="#i-micoff"]').length!==(trial==='B'?2:0))bad('unconfirmed mute');
      }
    }
    pick('width',248);pick('cap',false);pick('long',false);pick('placement','C');
    if(el('mute').value!=='A'||pane.querySelector('[data-mute] svg'))errors.push('reset');
    return {errors,rows};
  })()`);
  assert.deepEqual(mutedStreams.errors,[],'W58 muted and streaming in the same room');

  // W59 · Real profile styles with the same activity in each proposed layout.
  await resize(1240);
  const profileTrials=await read(`(()=>{
    const area=document.getElementById('profile-activity'),room=area.querySelector('#mp-room'),mic=area.querySelector('#mp-state');
    const errors=[],rows=[],rect=n=>n.getBoundingClientRect(),near=(a,b)=>Math.abs(a-b)<=.5;
    for(const state of ['mod','self','open'])for(const option of room.options){
      mic.value=state;room.value=option.value;room.dispatchEvent(new Event('change',{bubbles:true}));
      const activity='Streaming in '+room.value,reason=state==='mod'?'Muted by a moderator':state==='self'?'Muted':'';
      for(const sample of area.querySelectorAll('article')){
        const mode=sample.dataset.mode,card=sample.querySelector('.member-card'),avatar=sample.querySelector('.avatar');
        const status=sample.querySelector('.member-card-status'),mute=sample.querySelector('.mp-muted'),name=sample.querySelector('strong');
        const clipped=status.scrollWidth>status.clientWidth+1, a=rect(avatar), n=rect(name), r=rect(card), t=rect(status);
        const bad=why=>errors.push([state,room.value,mode,why]);
        if(!near(r.width,286)||!near(a.left-r.left,15)||!near(a.width,48)||!near(n.left-a.right,11)||
           !near(t.left,mode==='C'?a.left:n.left)||card.scrollWidth>card.clientWidth+1)bad('card geometry');
        if(mode!=='base'&&(clipped||status.scrollHeight>status.clientHeight+1||!status.textContent.startsWith(activity)||
          (reason&&!(mute||status).textContent.includes(reason))||(!reason&&sample.textContent.includes('Muted'))))bad('activity');
        if((mode==='B'&&!!reason)!==!!mute||mute&&(!near(rect(mute).left,n.left)||rect(mute).top<t.bottom-.5||
          mute.scrollWidth>mute.clientWidth+1))bad('mute line');
        if(mode==='base'&&state==='mod'&&room.selectedIndex===1&&!clipped)bad('baseline');
        rows.push({state,room:room.value,mode,height:r.height,clipped,space:t.width,full:status.scrollWidth});
      }
    }
    mic.value='mod';room.selectedIndex=1;mic.dispatchEvent(new Event('change',{bubbles:true}));
    return {errors,rows};
  })()`);
  assert.equal(profileTrials.rows.length,36);
  assert.deepEqual(profileTrials.errors,[],'W59 profile status');

  // W60 · Compare before/after positions in the same viewport.
  await resize(1240);
  const muteMoves=await read(`(()=>{
    const area=document.getElementById('profile-update'),get=id=>area.querySelector('#pu-'+id),rows=[],errors=[];
    const near=(a,b)=>Math.abs(a-b)<=.5,rect=n=>n.getBoundingClientRect();
    for(const edge of ['middle','top','bottom'])for(const room of get('room').options)for(const reason of get('mute').options){
      get('room').value=room.value;get('mute').value=reason.value;get('edge').value=edge;
      get('edge').dispatchEvent(new Event('change',{bubbles:true}));
      for(const sample of area.querySelectorAll('article')){
        const mode=sample.dataset.edge,before=sample.querySelector('.pu-before'),after=sample.querySelector('.pu-after');
        const delta=selector=>rect(after.querySelector(selector)).top-rect(before.querySelector(selector)).top;
        const growth=rect(after).height-rect(before).height,move=mode==='A'&&edge!=='bottom'||mode==='B'&&edge==='top'?growth:0;
        const bad=what=>errors.push([mode,edge,room.value,reason.value,what]);
        if(mode==='C'?!near(growth,0):growth<1)bad('space');
        for(const card of [before,after])if(!near(rect(card.querySelector('.member-card-actions .is-active')).left-rect(card).left,15)||
          !near(rect(card).right-rect(card.querySelector('.member-card-actions .chrome-btn:last-child')).right,15))bad('W61 edges');
        for(const sel of ['.member-vol-slider','.member-card-actions .chrome-btn','.member-card-actions .chrome-btn:last-child']){
          if(!near(delta(sel),move)||!near(rect(before.querySelector(sel)).left-rect(before).left,
            rect(after.querySelector(sel)).left-rect(after).left))bad(sel);
        }
        if(!near(rect(after).bottom-rect(before).bottom,move)||!near(rect(before).width,286)||
           !near(rect(after.querySelector('.mp-muted')).left,rect(after.querySelector('.member-card-name')).left)||
           after.querySelector('.mp-muted').textContent!==reason.value||before.querySelector('.mp-muted')?.checkVisibility({visibilityProperty:true})||
           !after.querySelector('.member-card-status').textContent.endsWith(room.value))bad('profile');
        rows.push({mode,edge,room:room.value,mute:reason.value,growth,volume:delta('.member-vol-slider'),watch:delta('.member-card-actions .chrome-btn:last-child')});
      }
    }
    get('edge').value='middle';get('room').selectedIndex=1;get('mute').selectedIndex=0;
    get('edge').dispatchEvent(new Event('change',{bubbles:true}));
    return {errors,rows};
  })()`);
  assert.equal(muteMoves.rows.length,36);
  assert.deepEqual(muteMoves.errors,[],'W60 control positions');

  // W61 · Profile action order, from the same call, with and without moderation.
  await resize(1240);
  const streamActions=await read(`(()=>{
    const area=document.getElementById('profile-actions'),get=id=>area.querySelector('#pa-'+id),rows=[],errors=[];
    const near=(a,b)=>Math.abs(a-b)<=.5,rect=n=>n.getBoundingClientRect();
    for(const end of [false,true])for(const room of get('room').options)for(const mod of [false,true]){
      get('room').value=room.value;get('mod').checked=mod;get('end').checked=end;
      get('end').dispatchEvent(new Event('change',{bubbles:true}));
      for(const sample of area.querySelectorAll('article')){
        const mode=sample.dataset.order,cards=[...sample.querySelectorAll('.member-card')];
        const bad=what=>errors.push([mode,end,room.value,mod,what]);
        const x=(card,sel)=>rect(card.querySelector(sel)).left-rect(card).left;
        const delta=x(cards[1],'.pa-message')-x(cards[0],'.pa-message');
        const watch=sample.querySelector('.pa-watch');
        if(mode==='B'&&(!near(x(sample.querySelector('[data-live="true"]'),'.pa-watch')+rect(watch).width,mod?235:271)||
           !getComputedStyle(sample.querySelector('h3'),'::after').content.includes('Selected')))bad('W61 selection');
        if(!near(delta,mode==='A'?(end?1:-1)*(rect(watch).width+8):0))bad('message shift');
        for(const sel of ['.member-vol-slider','.pa-message',...(mod?['.pa-shield']:[])]){
          if(!near(rect(cards[0].querySelector(sel)).top,rect(cards[1].querySelector(sel)).top))bad(sel);
        }
        for(const [index,card] of cards.entries()){
          const live=index===0?end:!end;
          const expected=live?(mode==='C'?['watch','message']:['message','watch']):['message'];
          if(mod)expected.push('shield');
          const actions=[...card.querySelectorAll('button')];
          if(actions.map(a=>a.dataset.ctl).join()!==expected.join()||
            card.querySelector('.member-card-status').textContent!==(live?'Streaming in ':'In ')+room.value)bad('order');
          if(!near(rect(card).width,286)||card.scrollWidth>card.clientWidth||
            mode==='B'&&!near(x(card,'.pa-message'),15)||mode==='C'&&live&&!near(x(card,'.pa-watch'),15))bad('geometry');
          for(const [i,a] of actions.entries()){
            if(i&&rect(a).left-rect(actions[i-1]).right<7.5)bad('gap');
            a.click();
            if(!sample.querySelector('.pa-note').textContent.endsWith(a.getAttribute('aria-label')||a.textContent))bad('preview');
          }
        }
        if(mod&&!near(x(cards[0],'.pa-shield'),x(cards[1],'.pa-shield')))bad('moderation');
        rows.push({mode,end,room:room.value,mod,delta});
      }
    }
    get('end').checked=false;get('room').selectedIndex=0;get('mod').checked=false;
    get('end').dispatchEvent(new Event('change',{bubbles:true}));
    return {errors,rows};
  })()`);
  assert.equal(streamActions.rows.length,24);
  assert.deepEqual(streamActions.errors,[],'W61 profile action placement');

  // W62 · Invitations when the profile owner is in a different call.
  await resize(1240);
  const inviteProfiles=await read(`(()=>{
    const area=document.getElementById('profile-invite'),get=id=>area.querySelector('#pi-'+id),rows=[],errors=[];
    if(getComputedStyle(area.querySelector('[data-invite="C"] h3'),'::after').content!=='"Selected"')errors.push('W62 C selection');
    const near=(a,b)=>Math.abs(a-b)<=.5,rect=n=>n.getBoundingClientRect();
    for(const live of [false,true])for(const room of get('room').options)for(const mod of [false,true]){
      get('room').value=room.value;get('mod').checked=mod;get('live').checked=live;
      get('live').dispatchEvent(new Event('change',{bubbles:true}));
      for(const sample of area.querySelectorAll('article')){
        const mode=sample.dataset.invite,card=sample.querySelector('.member-card'),row=card.querySelector('.pi-row');
        const bad=what=>errors.push([mode,live,room.value,mod,what]);
        const button=key=>card.querySelector('[data-ctl="'+key+'"]');
        const x=key=>rect(button(key)).left-rect(card).left;
        const invite=button('invite'),show=button('show'),destination='Invite to '+room.value;
        const check=()=>{
          if(!near(rect(card).width,286)||!near(x('message'),15)||card.scrollWidth>card.clientWidth+1||
             ((live||mod||mode==='B')&&!near(rect(row).right,rect(row.lastElementChild).right))||
             !near(rect(row).bottom,rect(card).bottom-15))bad('card');
          if(!!button('watch')!==live||!!button('shield')!==mod||!!invite!==(mode!=='base'))bad('actions');
          if(live&&!near(rect(button('watch')).right-rect(card).left,mod?235:271))bad('watch');
          for(const node of row.children)if(node.previousElementSibling&&rect(node).left-rect(node.previousElementSibling).right<7.5)bad('gap');
          if(invite&&!invite.hidden){
            if((invite.getAttribute('aria-label')||invite.textContent)!==destination||invite.scrollWidth>invite.clientWidth+1||
               invite.scrollHeight>invite.clientHeight+1)bad('label');
            if(mode!=='B'&&(!near(x('invite'),15)||!near(rect(invite).width,256)||!near(rect(row).top-rect(invite).bottom,8)))bad('invite line');
          }
        };
        check();
        const height=rect(card).height;
        if(show){
          if(!invite.hidden)bad('disclosure');
          if(!near(rect(show).left-rect(button('message')).right,8))bad('W64 Invite gap');
          show.click();check();
          if(invite.hidden||show.getAttribute('aria-expanded')!=='true'||document.activeElement!==invite)bad('open');
          invite.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
          if(!invite.hidden||document.activeElement!==show||get('note').textContent)bad('escape');
          show.click();
        }
        rows.push({mode,live,room:room.value,mod,height,open:rect(card).height,invite:invite?rect(invite).height:null});
        if(invite){
          invite.click();
          if(get('note').textContent!=='Preview only · '+destination)bad('preview');
          get('note').textContent='';
        }
      }
    }
    get('live').checked=true;get('room').selectedIndex=0;get('mod').checked=true;
    get('live').dispatchEvent(new Event('change',{bubbles:true}));
    return {errors,rows};
  })()`);
  assert.equal(inviteProfiles.rows.length,48);
  assert.deepEqual(inviteProfiles.errors,[],'W62 invitation layout');

  // W63 · A moved viewer must never confirm the previous room by accident.
  await resize(1240);
  const moveProfiles=await read(`(()=>{
    const area=document.getElementById('profile-move'),get=id=>area.querySelector('#pm-'+id);
    const selected=area.querySelector('[data-move="B"] h3');
    const rows=[],errors=[],near=(a,b)=>Math.abs(a-b)<=.5;
    if(getComputedStyle(selected,'::after').content!=='"Selected"')errors.push('W63 B selection');
    const change=(id,checked)=>{
      const el=get(id);
      if(checked!==undefined)el.checked=checked;
      el.dispatchEvent(new Event('change',{bubbles:true}));
    };
    for(const room of get('room').options)for(const mod of [false,true])for(const mode of ['A','B','C']){
      const article=area.querySelector('[data-move="'+mode+'"]'),card=article.querySelector('.member-card');
      const find=key=>card.querySelector('[data-ctl="'+key+'"]'),toggle=find('show');
      const rect=node=>node.getBoundingClientRect();
      const bottom=node=>rect(card).bottom-rect(node).bottom;
      const slider=card.querySelector('.member-vol-slider');
      const bad=what=>errors.push([room.value,mod,mode,what]);
      get('room').value=room.value;
      change('mod',mod);change('after',false);
      const old=find('invite'),line=bottom(old),volume=bottom(slider),left=rect(toggle).left;
      if(old.textContent!=='Invite to Studio')bad('before');
      if(!near(left-rect(find('message')).right,8))bad('W64 Invite gap');
      old.focus({preventScroll:true});
      change('after',true);
      const feedback=article.querySelector('.pm-status'),next=find('invite'),expanded=mode==='C';
      if(old.isConnected||document.activeElement!==toggle||!!next!==expanded||
        toggle.getAttribute('aria-expanded')!==String(expanded))bad('focus or disclosure');
      if(!near(rect(card).width,286)||!near(rect(find('message')).left-rect(card).left,15)||
         !near(bottom(toggle),15)||!near(rect(toggle).left,left)||!near(rect(find('watch')).right-rect(card).left,mod?235:271))bad('alignment');
      if(mode!=='A'&&(!near(bottom(feedback),line)||rect(feedback).height<27.5||feedback.closest('button')))bad('old spot');
      if(mode==='C'&&rect(feedback).top-rect(next).bottom<7.5)bad('new target');
      if(room.index===0&&!near(bottom(slider)-volume,mode==='A'?-36:mode==='B'?0:36))bad('slider');
      if(card.scrollWidth>card.clientWidth+1||feedback.scrollWidth>feedback.clientWidth+1)bad('overflow');
      rows.push({mode,room:room.value,mod,volumeShift:volume-bottom(slider),actionBottom:bottom(toggle),noticeHeight:rect(feedback).height});
      get('note').textContent='';
      old.click();
      feedback.click();
      if(mode==='B'){
        change('mod',!mod);
        if(feedback.hidden||feedback.textContent!=='Now in '+room.value+' · No invite sent'||find('invite'))bad('note persistence');
        change('mod',mod);
      }
      if(get('note').textContent||!find('show').isConnected)bad('stale click');
      if(toggle.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',repeat:true,cancelable:true,bubbles:true})))bad('repeat');
      if(!expanded)toggle.click();
      if(find('invite').textContent!=='Invite to '+room.value)bad('destination');
      if(mode==='B'&&!feedback.hidden)bad('stale note after reopening');
      find('invite').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
      if(find('invite')||document.activeElement!==toggle||get('note').textContent)bad('escape');
      change('after',true);
      if(find('invite')||!feedback.hidden)bad('closed during move');
      toggle.click();
      const confirm=find('invite');
      get('room').selectedIndex=(room.index+1)%3;
      confirm.click();
      if(get('note').textContent)bad('destination recheck');
      get('room').value=room.value;
      confirm.click();
      if(get('note').textContent!=='Preview only · Invite to '+room.value)bad('preview');
    }
    get('room').selectedIndex=0;
    change('mod',true);change('after',false);change('after',true);
    return {errors,rows};
  })()`);
  assert.equal(moveProfiles.rows.length,18);
  assert.deepEqual(moveProfiles.errors,[],'W63 open invitation on call change');

  // W64 · Check the invitation icon in both directions, including W63's note.
  await resize(1240);
  const watchProfiles=await read(`(()=>{
    const area=document.getElementById('profile-watch'),get=id=>area.querySelector('#pw-'+id);
    const selected=area.querySelector('[data-anchor="B"] h3');
    if(getComputedStyle(selected,'::after').content!=='"Selected"')throw Error('W64 B selection');
    const change=id=>get(id).dispatchEvent(new Event('change',{bubbles:true}));
    const rows=[],errors=[],near=(a,b)=>Math.abs(a-b)<=.5,rect=node=>node.getBoundingClientRect();
    const button=(card,key)=>card.querySelector('[data-ctl="'+key+'"]');
    get('full').checked=true;get('long').checked=true;
    for(const roomy of [false,true])for(const mod of [false,true])for(const end of [false,true])for(const state of [0,1,2]){
      get('roomy').checked=roomy;get('mod').checked=mod;get('end').checked=end;
      get('invite').selectedIndex=state;change('invite');
      for(const article of area.querySelectorAll('article')){
        const mode=article.dataset.anchor,cards=[...article.querySelectorAll('.member-card')];
        const bad=what=>errors.push([mode,roomy,mod,end,state,what]);
        const metrics=cards.map(card=>{
          const row=card.querySelector('.pi-row'),live=card.dataset.live==='true',box=rect(card);
          const x=key=>rect(button(card,key)).left-box.left;
          const items=[...row.querySelectorAll('button:not([hidden]):not([inert])')];
          if(items.map(i=>i.dataset.ctl).join()!==['message','show',...(live?['watch']:[]),...(mod?['shield']:[])].join())bad('order');
          if(!near(box.width,286)||!near(x('message'),15)||!near(box.bottom-rect(row).bottom,15)||
             (mod||live)&&!near(box.right-rect(items.at(-1)).right,15))bad('edges');
          if(mode==='B'&&!near(rect(button(card,'show')).left-rect(button(card,'message')).right,roomy?12:8))bad('left group');
          for(const [index,item] of items.entries()){
            const r=rect(item);
            if(!near(r.top+r.height/2,rect(row).top+rect(row).height/2)||r.width<23.5||
              (index&&r.left-rect(items[index-1]).right<(roomy?11.5:7.5))||item.scrollWidth>item.clientWidth+1)bad('spacing');
          }
          if(row.scrollWidth>row.clientWidth+1||card.scrollWidth>card.clientWidth+1)bad('overflow');
          const invite=button(card,'invite'),feedback=card.querySelector('.pm-status');
          if((!invite.hidden)!==(state===1)||(!feedback.hidden)!==(state===2)||
             (state===1&&(invite.scrollHeight>invite.clientHeight+1||!invite.textContent.includes('Friday'))))bad('invite');
          return {live,icon:x('show'),iconWidth:rect(button(card,'show')).width,watch:live?x('watch'):null,
            watchWidth:live?rect(button(card,'watch')).width:null,volume:rect(card.querySelector('.member-vol-slider')).top,edge:box.bottom};
        });
        const [before,after]=metrics,live=metrics.find(r=>r.live),idle=metrics.find(r=>!r.live);
        const delta=after.icon-before.icon;
        if(!near(before.volume,after.volume)||!near(before.edge,after.edge))bad('vertical alignment');
        if(mode==='A'){
          if(!near(idle.icon-live.icon,live.watchWidth+(roomy?12:8))||idle.icon<live.watch-.5||
             idle.icon+idle.iconWidth>live.watch+live.watchWidth+.5)bad('watch overlap');
        }else if(!near(delta,0))bad('icon moved');
        rows.push({mode,mod,roomy,end,state,delta,idle:idle.icon,live:live.icon,watch:live.watch});
      }
    }
    get('roomy').checked=false;get('end').checked=false;get('invite').selectedIndex=2;change('invite');
    const card=area.querySelector('[data-anchor="B"] .member-card');
    const toggle=button(card,'show'),send=button(card,'invite');
    const flip=()=>{get('end').checked=!get('end').checked;change('end')};
    toggle.focus({preventScroll:true});flip();
    if(document.activeElement!==toggle||card.querySelector('.pm-status').hidden)errors.push('lost note or focus');
    toggle.click();flip();
    if(send.hidden||document.activeElement!==send||send.textContent!=='Invite to Workshop')errors.push('lost confirmation');
    send.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
    if(document.activeElement!==toggle||!send.hidden||get('note').textContent)errors.push('escape');
    flip();button(card,'watch').focus({preventScroll:true});flip();
    if(document.activeElement!==button(card,'message'))errors.push('Watch focus fallback');
    get('full').checked=false;get('long').checked=false;get('invite').selectedIndex=0;change('invite');
    return {rows,errors};
  })()`);
  assert.equal(watchProfiles.rows.length,72);
  assert.deepEqual(watchProfiles.errors,[],'W64 invitation and Watch placement');

  // W65 · Hit-test compact and full-height desktop profile actions.
  await resize(1240);
  const tapProfiles=await read(`(()=>{
    const area=document.getElementById('profile-taps'),get=id=>area.querySelector('#pt-'+id);
    const selected=area.querySelector('[data-size-choice="B"] h3');
    if(getComputedStyle(selected,'::after').content!=='"Selected"')throw Error('W65 B selection');
    const change=id=>get(id).dispatchEvent(new Event('change',{bubbles:true}));
    const rows=[],errors=[],near=(a,b)=>Math.abs(a-b)<=.5,rect=node=>node.getBoundingClientRect();
    const button=(card,key)=>card.querySelector('[data-ctl="'+key+'"]');
    get('full').checked=true;
    const anchors=new Map();
    for(const state of [0,1,2,3])for(const live of [false,true])for(const mod of [false,true]){
      get('mod').checked=mod;get('live').checked=live;get('state').selectedIndex=state;change('state');
      for(const article of area.querySelectorAll('article')){
        const [mouse,card]=article.querySelectorAll('.member-card'),mode=card.dataset.tap;
        const bad=what=>errors.push([mode,state,live,mod,what]);
        const row=card.querySelector('.pi-row');
        row.scrollIntoView({block:'center',behavior:'instant'});
        const box=rect(card),r=rect(row),items=[...row.querySelectorAll('button:not([hidden])')];
        const expected=mode==='A'?28:44,faceSize=mode==='C'?44:28;
        if(!near(box.width,286)||!near(r.height,expected)||!near(box.bottom-r.bottom,mode==='B'?7:15)||
           !near(rect(mouse).bottom,box.bottom)||card.scrollWidth>card.clientWidth+1)bad('card');
        if(!state&&!near(box.height-rect(mouse).height,mode==='C'?16:0))bad('height');
        if(!near(rect(items[0]).left-box.left,15)||!near(rect(items[1]).left-rect(items[0]).right,8)||
          ((mod||live)&&!near(box.right-rect(items.at(-1)).right,15)))bad('edges');
        const targetRects={};
        for(const [i,item] of items.entries()){
          const t=rect(item),face=rect(item.querySelector('.chrome-btn')||item),x=t.left+t.width/2,y=t.top+t.height/2;
          const key=item.dataset.ctl;
          if(!near(t.height,expected)||t.width<expected-.5||!near(face.height,faceSize)||
            !near(face.left+face.width/2,x)||!near(face.top+face.height/2,y)||!near(r.top+expected/2,y))bad('target '+key);
          if(i&&t.left-rect(items[i-1]).right<7.5)bad('gap');
          for(const [px,py] of [[t.left+1,y],[t.right-1,y],[x,t.top+1],[x,t.bottom-1]])
            if(document.elementFromPoint(px,py)?.closest('button')!==item)bad('hit '+key);
          if(i&&document.elementFromPoint(t.left-4,y)?.closest('button'))bad('gap hit');
          targetRects[key]={x:t.left-box.left,width:t.width,height:t.height,faceHeight:face.height};
        }
        const offset=targetRects.show.x;
        if(anchors.has(mode)&&!near(anchors.get(mode),offset))bad('Invite moved');
        anchors.set(mode,offset);
        const confirm=button(card,'invite'),notice=card.querySelector('.pm-status');
        if(state){
          const line=state===3?notice:confirm,l=rect(line);
          if(!near(l.width,256)||l.height<expected-.5||!near(r.top-l.bottom,8)||line.scrollHeight>line.clientHeight+1)bad('invitation');
          if(state===3&&document.elementFromPoint(l.left+8,l.top+8)?.closest('button'))bad('note hit');
        }
        if(r.top-rect(card.querySelector('.member-vol-slider')).bottom<8)bad('slider');
        rows.push({mode,state,live,mod,cardHeight:box.height,targets:targetRects});
      }
    }
    get('full').checked=false;get('state').selectedIndex=0;change('state');
    return {rows,errors};
  })()`);
  assert.equal(tapProfiles.rows.length,48);
  assert.deepEqual(tapProfiles.errors,[],'W65 profile tap areas');

  // W66 · Compare profile volume targets and keep the slider still through 100%.
  await resize(1240);
  const volumeProfiles=await read(`(()=>{
    const area=document.getElementById('profile-volume'),get=id=>area.querySelector('#pv-'+id);
    const selected=area.querySelector('[data-volume-choice="B"] h3');
    if(getComputedStyle(selected,'::after').content!=='"Selected"')throw Error('W66 B selection');
    const rows=[],errors=[],near=(a,b)=>Math.abs(a-b)<=.5,rect=node=>node.getBoundingClientRect();
    const set=(slider,value)=>{slider.value=value;slider.dispatchEvent(new Event('input',{bubbles:true}))};
    get('full').checked=true;
    for(const state of [0,1,2]){
      get('state').selectedIndex=state;
      get('state').dispatchEvent(new Event('change',{bubbles:true}));
      for(const article of area.querySelectorAll('article')){
        const [mouse,card]=article.querySelectorAll('.member-card'),mode=article.dataset.volumeChoice;
        const slider=card.querySelector('.member-vol-slider'),reset=card.querySelector('.member-card-reset'),mute=card.querySelector('.pv-mute');
        const bad=what=>errors.push([state,mode,what]);
        const large=mode!=='A';
        if(mode==='B'&&parseFloat(getComputedStyle(slider).getPropertyValue('--pv-thumb'))!==20)bad('W67 handle');
        set(slider,140);
        slider.scrollIntoView({block:'center',behavior:'instant'});
        const box=rect(card),r=rect(slider),m=rect(mute),a=rect(reset),row=rect(card.querySelector('.pi-row'));
        const delta=box.height-rect(mouse).height;
        if(!near(box.width,286)||!near(rect(mouse).bottom,box.bottom)||!near(row.height,44)||
           !near(row.bottom,box.bottom-7)||!near(r.left,box.left+15)||!near(m.right,box.right-15))bad('edges');
        if(!near(r.height,large?44:20)||!near(r.width,mode==='C'?152:256)||!near(m.width,large?44:28)||
           !near(m.height,large?44:28)||!near(a.height,large?44:24)||!near(rect(mute.firstElementChild).height,28))bad('size');
        // W65 adds 24 px to an open touch invitation or its replacement note.
        const volumeDelta=delta-(state?24:0);
        if((mode==='B'&&!near(volumeDelta,43))||(mode==='A'&&!near(volumeDelta,0)))bad('growth');
        if(large&&(a.width<43.5||m.left-a.right<7.5||(mode==='B'?r.top-m.bottom:a.left-r.right)<7.5))bad('gap');
        const next=card.querySelector('.pi-destination:not([hidden]),.pm-status:not([hidden]),.pi-row');
        if(rect(next).top-r.bottom<7.5)bad('actions overlap');
        for(const target of [slider,reset,mute]){
          const t=rect(target),x=t.left+t.width/2,y=t.top+t.height/2;
          for(const [px,py] of [[t.left+1,y],[t.right-1,y],[x,t.top+1],[x,t.bottom-1]])
            if(!target.contains(document.elementFromPoint(px,py)))bad('hit '+target.className);
        }
        for(const value of [0,5,95,100,105,200]){
          set(slider,value);
          if(!near(rect(slider).width,r.width)||!near(rect(slider).left,r.left)||!near(rect(slider).top,r.top)||
            !near(rect(mute).left,m.left)||reset.hidden!==(value===100))bad('movement '+value);
          if(mute.getAttribute('aria-label')!==(value?'Mute':'Unmute')+' Mara'||slider.getAttribute('aria-valuetext')!==(value?value+'%':'Muted'))bad('label');
        }
        set(slider,140);mute.click();
        if(slider.value!=='0'||mute.querySelector('use').getAttribute('href')!=='#i-volx')bad('mute');
        mute.click();if(slider.value!=='140')bad('restore');
        reset.focus({preventScroll:true});reset.click();
        if(slider.value!=='100'||!reset.hidden||document.activeElement!==slider)bad('reset');
        rows.push({mode,state,card:box.height,delta,slider:[r.width,r.height],mute:[m.width,m.height],reset:[a.width,a.height]});
      }
    }
    set(area.querySelector('input[type=range]'),140);
    get('full').checked=false;get('state').selectedIndex=0;
    get('state').dispatchEvent(new Event('change',{bubbles:true}));
    return {rows,errors};
  })()`);
  assert.equal(volumeProfiles.rows.length,9);
  assert.deepEqual(volumeProfiles.errors,[],'W66 profile volume controls');

  // W67 · All three handle sizes share the same 44 px input and 41 values.
  await resize(1240);
  const thumbProfiles=await read(`(()=>{
    const area=document.getElementById('profile-thumb'),get=id=>area.querySelector('#ph-'+id);
    const selected=area.querySelector('[data-thumb-choice="B"] h3');
    if(getComputedStyle(selected,'::after').content!=='"Selected"')throw Error('W67 B selection');
    const rows=[],errors=[],near=(a,b)=>Math.abs(a-b)<=.5,rect=node=>node.getBoundingClientRect();
    const set=(slider,value)=>{slider.value=value;slider.dispatchEvent(new Event('input',{bubbles:true}))};
    get('full').checked=true;
    for(const state of [0,1,2]){
      get('state').selectedIndex=state;
      get('state').dispatchEvent(new Event('change',{bubbles:true}));
      for(const article of area.querySelectorAll('article')){
        const [mouse,card]=article.querySelectorAll('.member-card'),mode=article.dataset.thumbChoice;
        const slider=card.querySelector('.member-vol-slider'),reset=card.querySelector('.member-card-reset'),mute=card.querySelector('.pv-mute');
        const bad=what=>errors.push([state,mode,what]),size={A:12,B:20,C:28}[mode];
        slider.scrollIntoView({block:'center',behavior:'instant'});
        const box=rect(card),r=rect(slider),m=rect(mute),style=getComputedStyle(slider);
        if(!near(r.width,256)||!near(r.height,44)||!near(r.left,box.left+15)||!near(m.right,box.right-15)||
          !near(m.height,44)||!near(r.top-m.bottom,8)||!near(box.bottom,rect(mouse).bottom)||
          !near(rect(mouse.querySelector('input')).height,20))bad('W66 layout');
        if(parseFloat(style.getPropertyValue('--pv-thumb'))!==size||slider.step!=='5'||slider.max!=='200'||slider.min!=='0')bad('size or range');
        for(const [x,y] of [[r.left+1,r.top+22],[r.right-1,r.top+22],[r.left+128,r.top+1],[r.left+128,r.bottom-1]])
          if(document.elementFromPoint(x,y)!==slider)bad('hit');
        for(let pct=0;pct<=200;pct+=5){
          set(slider,pct);
          if(!near(rect(slider).left,r.left)||!near(rect(slider).top,r.top)||!near(rect(slider).width,256)||
             reset.hidden!==(pct===100)||Number(slider.value)!==pct||slider.getAttribute('aria-valuetext')!==(pct?pct+'%':'Muted')||
             parseFloat(slider.style.getPropertyValue('--range-pct'))!==pct/2)bad('value '+pct);
        }
        rows.push({mode,state,size,width:r.width,height:r.height,stepTravel:(r.width-size)/40});
      }
    }
    set(area.querySelector('input[type=range]'),140);
    get('full').checked=false;get('state').selectedIndex=0;
    get('state').dispatchEvent(new Event('change',{bubbles:true}));
    return {rows,errors};
  })()`);
  assert.equal(thumbProfiles.rows.length,9);
  assert.deepEqual(thumbProfiles.errors,[],'W67 slider layout and values');

  // W68 · Compare only the three Voice & audio volume fields.
  await resize(1240);
  const settingsSliders=await read(`(()=>{
    const area=document.getElementById('settings-volume-touch'), picker=area.querySelector('select');
    const selected=area.querySelector('.sv-trials h3 em');
    if(selected?.textContent!=='Selected'||selected.parentElement.nextElementSibling.dataset.sv!=='B')
      throw new Error('W68 B must be selected');
    const rows=[],errors=[], box=node=>node.getBoundingClientRect();
    for(const i of [0,1,2]){
      picker.selectedIndex=i;picker.dispatchEvent(new Event('change'));
      const panels=[...area.querySelectorAll('.sv-panel')], first=box(panels[0].querySelector('.sv-level'));
      for(const panel of panels){
        const mode=panel.dataset.sv, input=panel.querySelector('input'), output=panel.querySelector('output');
        const rect=box(input), row=box(panel.querySelector('.sv-level')), thumb=parseFloat(getComputedStyle(panel).getPropertyValue('--sv-size'));
        const check=(condition,label)=>{if(!condition)errors.push([i,mode,label])};
        check(rect.height===(mode==='mouse'?20:44),'target');
        check(thumb===(mode==='mouse'||mode==='A'?12:20),'handle');
        check(input.max===(i?'200':'100')&&input.step===(i?'5':'1'),'scale');
        check(mode==='C'?row.height>first.height:Math.abs(row.height-first.height)<.5,'row height');
        check(Math.abs(box(output).right-box(panels[0].querySelector('output')).right)<.5,'value edge');
        if(!i)check(Math.abs(box(output).right-box(panel.querySelector('.sv-output')).right)<.5,'Output edge');
        check(Math.abs(rect.y+rect.height/2-box(output).y-box(output).height/2)<.5,'vertical centre');
        check(Math.abs(box(panel.querySelector('.range-field')).width-(mode==='C'?row.width-32:240))<.5,'field width');
        const value=input.value;
        for(const v of [0,100,Number(input.max)]){
          input.value=v;input.dispatchEvent(new Event('input'));
          check(output.textContent===v+'%'&&input.getAttribute('aria-valuetext')===v+'%','reading');
          check(box(input).x===rect.x&&box(input).width===rect.width,'steady track');
        }
        input.value=value;input.dispatchEvent(new Event('input'));
        rows.push({setting:picker.value,mode,row:row.height,target:rect.height,thumb,track:rect.width,travelPerStep:(rect.width-thumb)*input.step/input.max});
      }
    }
    picker.selectedIndex=0;picker.dispatchEvent(new Event('change'));
    return {rows,errors};
  })()`);
  assert.equal(settingsSliders.rows.length,12);
  assert.deepEqual(settingsSliders.errors,[],'W68 volume layout and alignment');

  // W69 · Compare the bottom controls of a single desktop picture.
  await resize(1240);
  const streamVolumeTrial=await read(`(()=>{
    const area=document.getElementById('stream-volume-touch'), picker=area.querySelector('select');
    const selected=area.querySelector('.wv-list h3 em');
    if(selected?.textContent!=='Selected'||selected.parentElement.nextElementSibling.dataset.wv!=='B')
      throw new Error('W69 B must be selected');
    const rows=[],errors=[], box=node=>node.getBoundingClientRect();
    for(const width of [720,540,510,509,360,300]){
      picker.value=width;picker.dispatchEvent(new Event('change'));
      for(const frame of area.querySelectorAll('.wv-scene')){
        frame.scrollIntoView({block:'center',behavior:'instant'});
        const mode=frame.dataset.wv, touch=mode!=='mouse', narrow=width<510;
        const slider=frame.querySelector('input'), speaker=frame.querySelector('.stream-speaker');
        const panel=box(frame), input=box(slider), mute=box(speaker), bar=box(frame.querySelector('.vol')), actions=box(frame.querySelector('.br'));
        const check=(condition,label)=>{if(!condition)errors.push([width,mode,label])};
        const thumb=touch?parseFloat(getComputedStyle(frame).getPropertyValue('--wv-thumb')):12;
        check(panel.width===width,'picture width');
        check(input.height===(touch?44:4)&&mute.height===(touch?44:18)&&mute.width===mute.height,'tap areas');
        check(thumb===(mode==='B'||mode==='C'?20:12),'thumb');
        check(input.width===(thumb===12||width===510?90:120),'slider width');
        check(bar.height===(mode==='C'?44:28),'bar height');
        check(Math.abs(input.y+input.height/2-mute.y-mute.height/2)<.5,'centres');
        check(input.left-mute.right>=7.5,'tap gap');
        check(mute.left>=panel.left&&bar.right<=panel.right&&input.bottom<=panel.bottom,'bounds');
        const gap=narrow?actions.top-Math.max(input.bottom,mute.bottom,bar.bottom):actions.left-bar.right;
        check(gap>=7.5,'actions clearance '+gap);
        check(Boolean(frame.querySelector('.stream-vol-btn').offsetWidth)===narrow,'disclosure');
        if(touch)for(const el of [slider,speaker]){
          const r=box(el);
          for(const [x,y] of [[r.left+1,r.top+22],[r.right-1,r.top+22],[r.left+r.width/2,r.top+1],[r.left+r.width/2,r.bottom-1]])
            check(el.contains(document.elementFromPoint(x,y)),'edge hit '+el.tagName);
        }
        const original=slider.value;
        for(const v of [0,100,original]){
          slider.value=v;slider.dispatchEvent(new Event('input'));
          check(frame.querySelector('.stream-vol-readout').textContent===v+'%'&&box(slider).left===input.left,'fixed reading');
        }
        rows.push({width,mode,thumb,track:input.width,height:input.height,bar:bar.width,barHeight:bar.height,gap});
      }
    }
    picker.selectedIndex=0;picker.dispatchEvent(new Event('change'));
    return {rows,errors};
  })()`);
  assert.equal(streamVolumeTrial.rows.length,24);
  assert.deepEqual(streamVolumeTrial.errors,[],'W69 volume controls');

  // W70 · One focused stream. Measure both sides of the W69 volume breakpoint.
  await resize(1240);
  const streamActionTrial=await read(`(()=>{
    const area=document.getElementById('stream-action-touch'), picker=area.querySelector('select');
    const selected=area.querySelector('.wv-list h3 em');
    if(selected?.textContent!=='Selected'||selected.parentElement.nextElementSibling.dataset.variant!=='A')
      throw new Error('W70 A must be selected');
    const rows=[],errors=[], box=node=>node.getBoundingClientRect();
    for(const state of ['audio','native','silent']){
      for(const id of ['native','silent']){
        const option=area.querySelector('#wa-'+id);
        option.checked=state===id;option.dispatchEvent(new Event('change'));
      }
      for(const option of picker.options){
        const width=Number(option.value), narrow=width<510, audio=state!=='silent';
        picker.value=width;picker.dispatchEvent(new Event('change'));
        for(const frame of area.querySelectorAll('.wv-scene')){
          frame.scrollIntoView({block:'center',behavior:'instant'});
          const mode=frame.dataset.variant,touch=mode!=='mouse',picture=box(frame);
          const check=(pass,label)=>{if(!pass)errors.push([state,width,mode,label])};
          const buttons=[...frame.querySelectorAll('.wa-action')].filter(el=>el.offsetWidth);
          const row=box(frame.querySelector('.stream-actions')), stopLabel=!!frame.querySelector('.stop-label').offsetWidth;
          const speaker=box(frame.querySelector('.stream-speaker')), bar=box(frame.querySelector('.vol'));
          check(picture.width===width&&row.left>=picture.left&&row.right<=picture.right,'bounds');
          check(buttons.length===5+(narrow&&audio?1:0)-(state==='native'?1:0),'count');
          check(Math.abs(picture.right-box(buttons.at(-1).firstElementChild).right-12)<.5,'trailing inset');
          check(!narrow||!stopLabel,'narrow Stop label');
          if(state==='audio'&&touch){
            if(width===720)check(stopLabel,'label in wide picture');
            if(width===510)check(!stopLabel,'compact Stop beside volume');
          }
          check(!audio||!touch||box(frame.querySelector('input')).height===44,'W69 input');
          const clearance=narrow?row.top-Math.max(speaker.bottom,bar.bottom):row.left-bar.right;
          check(audio?clearance>=7.5:!bar.width,'volume clearance '+clearance);
          if(!narrow&&audio)check(Math.abs(bar.y+bar.height/2-row.y-row.height/2)<.5,'volume centre');
          let previous;
          for(const el of buttons){
            const r=box(el), face=box(el.firstElementChild);
            check(r.height===(touch?44:28)&&r.width>=(touch?44:32),'target '+el.dataset.action);
            check(face.height===28&&Math.abs(face.y+14-picture.bottom+26)<.5,'face centre');
            if(el.dataset.action!=='stop'||!stopLabel)check(face.width===(mode==='B'?36:32),'face width');
            if(previous)check(r.left>=previous.right-.1&&Math.abs(r.left-previous.right-(mode==='C'?Math.max(0,Math.min(8,(width-276)/5)):touch?0:8))<.5,'gap');
            for(const [x,y] of [[r.left+1,r.top+r.height/2],[r.right-1,r.top+r.height/2],[r.left+r.width/2,r.top+1],[r.left+r.width/2,r.bottom-1]])
              check(el.contains(document.elementFromPoint(x,y)),'edge hit '+el.dataset.action);
            previous=r;
          }
          rows.push({state,width,mode,stopLabel,count:buttons.length,actions:row.width,clearance:audio?clearance:null});
        }
      }
    }
    const silent=area.querySelector('#wa-silent');silent.checked=false;silent.dispatchEvent(new Event('change'));
    picker.selectedIndex=0;picker.dispatchEvent(new Event('change'));
    return {rows,errors};
  })()`);
  assert.equal(streamActionTrial.rows.length,156);
  assert.deepEqual(streamActionTrial.errors,[],'W70 action alignment and hits');

  // W71 · Check Stop watching as the slider folds and labels change.
  await resize(1240);
  const stopWording=await read(`(()=>{
    const area=document.getElementById('stream-stop-touch'), picker=area.querySelector('select');
    const selected=area.querySelector('.wv-list h3 em');
    if(selected?.textContent!=='Selected'||selected.parentElement.nextElementSibling.dataset.choice!=='B')
      throw new Error('W71 B must be selected');
    const rows=[],errors=[], box=node=>node.getBoundingClientRect();
    for(const state of ['audio','native','silent']){
      for(const id of ['native','silent']){
        const option=area.querySelector('#ws-'+id);
        option.checked=state===id;option.dispatchEvent(new Event('change'));
      }
      for(const option of picker.options){
        const width=Number(option.value);
        picker.value=width;picker.dispatchEvent(new Event('change'));
        let statsX;
        for(const frame of area.querySelectorAll('.wv-scene')){
          frame.scrollIntoView({block:'center',behavior:'instant'});
          const mode=frame.dataset.choice, touch=mode!=='mouse', picture=box(frame);
          const check=(pass,label)=>{if(!pass)errors.push([state,width,mode,label])};
          const stop=frame.querySelector('[data-action="stop"]'), label=stop.querySelector('.stop-label');
          const r=box(stop), stats=box(frame.querySelector('[data-action="stats"]')), bar=box(frame.querySelector('.vol'));
          const word=label.offsetWidth?label.textContent:'×', clearance=r.left-(bar.width?bar.right:picture.left);
          check(picture.width===width&&clearance>=(bar.width?7.5:5.5),'clearance '+clearance);
          check(stop.getAttribute('aria-label')==='Stop watching','accessible name');
          check(r.height===(touch?44:28)&&r.width>=(touch?44:32),'target');
          check(Math.abs(picture.bottom-r.y-r.height/2-26)<.5,'centre');
          check(Math.abs(stats.left-r.right-(touch?0:8))<.5,'Stats gap');
          if(touch){
            statsX??=stats.left;
            check(Math.abs(statsX-stats.left)<.5,'other controls shift');
            if(state==='audio'&&width===492)check(word===({A:'×',B:'Stop',C:'Stop watching'})[mode],'three labels');
            if(state==='audio'&&width===510)check(word===(mode==='B'?'Stop':'×'),'inline slider');
            if(state==='audio'&&width===276)check(word==='×','six actions');
            if(mode==='B'&&state==='audio')
              check(word===(width>=559?'Stop watching':width>=313?'Stop':'×'),'English label boundary');
            if(width===720)check(word==='Stop watching','wide label');
          }else check(word===(width>=510?'Stop watching':'×'),'mouse');
          for(const [x,y] of [[r.left+1,r.top+r.height/2],[r.right-1,r.top+r.height/2],[r.left+r.width/2,r.top+1],[r.left+r.width/2,r.bottom-1]])
            check(stop.contains(document.elementFromPoint(x,y)),'edge hit');
          rows.push({state,width,mode,word,target:r.width,clearance,stats:stats.left-picture.left});
        }
      }
    }
    const silent=area.querySelector('#ws-silent');silent.checked=false;silent.dispatchEvent(new Event('change'));
    picker.value='492';picker.dispatchEvent(new Event('change'));
    return {rows,errors};
  })()`);
  assert.equal(stopWording.rows.length,204);
  assert.deepEqual(stopWording.errors,[],'W71 labels and alignment');

  // W72 · Height-limited single-stream pictures with space on either side.
  assert.equal(await read("document.querySelector('#stream-overflow-touch .wo-example:has([data-case=B]) h3 em').textContent"),'Selected');
  await resize(1240);
  const shortPictures={rows:[],errors:[]};
  for(const state of ['audio','native','silent','both'])for(const tile of [328,488,640]){
    const part=await read(`(()=>{
      const state='${state}', tile=${tile};
      const area=document.getElementById('stream-overflow-touch'), get=id=>area.querySelector('#wo-'+id);
      const rows=[],errors=[], box=node=>node.getBoundingClientRect();
      get('native').checked=state==='native'||state==='both';
      get('silent').checked=state==='silent'||state==='both';
      get('tile').value=tile;
      for(const option of get('size').options){
        const h=Number(option.value), width=h*16/9, count=6-Number(get('native').checked)-Number(get('silent').checked);
        get('size').value=h;get('size').dispatchEvent(new Event('change'));
        for(const frame of area.querySelectorAll('.wv-scene')){
          frame.scrollIntoView({block:'center',behavior:'instant'});
          const key=frame.dataset.case, check=(pass,name)=>{if(!pass)errors.push([state,tile,h,key,name])};
          const outer=box(frame),pic=box(frame.querySelector('.stream-picture')),row=box(frame.querySelector('.wo-row'));
          const buttons=[...frame.querySelectorAll('.wo-row .wa-action')], overflow=width<count*44+12;
          const fold=overflow&&key==='B', centre=overflow&&key==='C';
          check(outer.width===tile&&Math.abs(pic.width-width)<.5&&Math.abs(pic.height-h)<.5,'picture size');
          check(Math.abs(pic.x+pic.width/2-outer.x-tile/2)<.5,'picture centre');
          if(key==='before')continue;
          check(buttons.length===(fold?(get('silent').checked?3:4):count),'action count');
          check(row.left>=outer.left&&row.right<=outer.right,'tile bounds');
          check(Math.abs(pic.bottom-row.top-48)<.5&&row.height===44,'vertical position');
          const right=key==='A'?Math.max(pic.right-6,outer.left+6+row.width):pic.right-6;
          check(Math.abs(centre?row.x+row.width/2-pic.x-pic.width/2:row.right-right)<.5,'anchor');
          check(!fold||row.left>=pic.left,'More stays in picture');
          check(buttons[0].getAttribute('aria-label')==='Stop watching'&&buttons.at(-1).dataset.action==='full','end actions');
          let edge=row.left;
          for(const button of buttons){
            const r=box(button), face=box(button.firstElementChild);
            check(r.width>=44&&r.height===44&&Math.abs(edge-r.left)<.5&&face.height===28,'W70 targets');
            edge=r.right;
            for(const [x,y] of [[r.left+1,r.top+22],[r.right-1,r.top+22],[r.left+r.width/2,r.top+1],[r.left+r.width/2,r.bottom-1]])
              check(button.contains(document.elementFromPoint(x,y)),'edge hit '+button.dataset.action);
          }
          const volume=frame.querySelector('[data-action="volume"]');
          if(volume){
            volume.click();
            const slider=frame.querySelector('input'), speaker=frame.querySelector('.stream-speaker');
            check(document.activeElement===slider&&box(slider).width===120&&box(slider).height===44,'W69 volume');
            check(box(speaker).left>=outer.left&&Math.abs(row.top-box(slider).bottom-8)<.5,'volume clearance');
            const top=frame.querySelector('.wo-top');
            check(top.hidden||box(slider).top-box(top).bottom>=7.5,'upper controls');
            slider.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
            check(!slider.offsetWidth&&document.activeElement===volume,'volume Escape');
          }
          rows.push({state,tile,picture:pic.width,height:h,key,buttons:buttons.length,left:row.left-pic.left,right:pic.right-row.right});
        }
      }
      return {rows,errors};
    })()`);
    shortPictures.rows.push(...part.rows);
    shortPictures.errors.push(...part.errors);
  }
  await read(`(()=>{
    const get=id=>document.getElementById('wo-'+id);
    get('native').checked=get('silent').checked=false;
    get('tile').value='488';get('size').value='116';get('size').dispatchEvent(new Event('change'));
    return true;
  })()`);
  assert.equal(shortPictures.rows.length,216);
  assert.deepEqual(shortPictures.errors,[],'W72 narrow picture controls');

  // W73 · Compare open volume bars on either side of the two label thresholds.
  assert.equal(await read("document.querySelector('#stream-sound-touch .wo-example:has([data-case=A]) h3 em').textContent"),'Selected');
  await resize(1240);
  const volumeOverlays=[];
  for(const native of [false,true])for(const tile of [328,488,640]){
    const result=await read(`(()=>{
      const area=document.getElementById('stream-sound-touch'), get=id=>area.querySelector('#wsv-'+id);
      const rows=[],errors=[], box=node=>node.getBoundingClientRect();
      get('native').checked=${native};
      get('tile').value=${tile};
      for(const option of get('size').options){
        const h=Number(option.value);
        get('size').value=h;get('size').dispatchEvent(new Event('change'));
        for(const frame of area.querySelectorAll('.wv-scene')){
          if(frame.dataset.case==='before')continue;
          frame.scrollIntoView({block:'center',behavior:'instant'});
          const key=frame.dataset.case, check=(pass,name)=>{if(!pass)errors.push([h,key,name])};
          const outer=box(frame),pic=box(frame.querySelector('.stream-picture'));
          const row=frame.querySelector('.wo-row'), top=frame.querySelector('.wo-top');
          const sound=frame.querySelector('.wo-sound'), speaker=sound.querySelector('button'), slider=sound.querySelector('input');
          const volume=row.querySelector('[data-action="volume"]'), done=sound.querySelector('.wo-done');
          const compact=key==='B'&&h>=136&&h<148, swap=key==='C'&&h<148;
          const input=box(slider),mute=box(speaker),bar=box(sound);
          check(frame.getAttribute('aria-label').includes('Mara'),'stream name');
          check(!sound.hidden&&volume.getAttribute('aria-expanded')==='true','open');
          check(row.hidden===swap&&Boolean(done)===swap,'controls');
          check(top.hidden===(h<148&&!compact&&!swap),'labels');
          check(top.hidden||input.top-box(top).bottom>=7.5,'label gap');
          check(top.hidden||(box(top.lastElementChild).width===0)===compact,'quality');
          check(!compact||box(top).height===16,'compact height');
          check(input.width===120&&input.height===44&&mute.width===44&&mute.height===44,'targets');
          check(mute.top===input.top&&input.left-mute.right>=7.5,'alignment');
          check(bar.left>=outer.left&&bar.right<=outer.right&&input.top>=outer.top,'bounds');
          check(Math.abs(input.bottom-pic.bottom+(swap?4:56))<.5,'vertical position');
          if(!swap)check(Math.abs(box(row).top-input.bottom-8)<.5,'action gap');
          for(const node of [speaker,slider,...(done?[done]:[])]){
            const r=box(node);
            check(r.height>=44&&r.width>=44,'tap dimensions');
            for(const x of [r.left+2,r.right-2])
              check(node.contains(document.elementFromPoint(x,r.top+22)),'hit '+node.className);
          }
          if(done)done.click();
          else volume.click();
          check(sound.hidden&&!top.hidden&&!row.hidden&&box(top.lastElementChild).width>0,'close');
          check(box(row).left>=pic.left&&box(row).right<=pic.right&&Math.abs(box(row).bottom-pic.bottom+4)<.5,'W72');
          check(Boolean(row.querySelector('[data-action="more"]'))===(pic.width<(${native}?232:276)),'More');
          volume.click();
          check(document.activeElement===slider,'focus');
          slider.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
          check(sound.hidden&&document.activeElement===volume&&volume.getAttribute('aria-expanded')==='false','Escape');
          rows.push({native:${native},tile:outer.width,picture:pic.width,height:h,key,compact,swap,bar:bar.width,left:bar.left-pic.left,right:pic.right-bar.right});
        }
      }
      get('size').value='136';get('tile').value='488';get('native').checked=false;
      get('size').dispatchEvent(new Event('change'));
      return {rows,errors};
    })()`);
    assert.deepEqual(result.errors,[],'W73 volume clearance '+tile+' native='+native);
    volumeOverlays.push(...result.rows);
  }
  assert.equal(volumeOverlays.length,126);

  // W74 · Compare bar width, percentage and slider travel inside one focused picture.
  assert.equal(await read("document.querySelector('#stream-width-touch .wo-example:has([data-case=B]) h3 em').textContent"),'Selected');
  await resize(1240);
  const narrowVolumeBars=[];
  for(const native of [false,true])for(const tile of [328,488,640]){
    const result=await read(`(()=>{
      const area=document.getElementById('stream-width-touch'), get=id=>area.querySelector('#wvw-'+id);
      const rows=[],errors=[], box=node=>node.getBoundingClientRect();
      get('native').checked=${native};
      get('tile').value=${tile};
      for(const option of get('size').options){
        const h=Number(option.value);
        get('size').value=h;get('size').dispatchEvent(new Event('change'));
        for(const frame of area.querySelectorAll('.wv-scene')){
          if(frame.dataset.case==='before')continue;
          frame.scrollIntoView({block:'center',behavior:'instant'});
          const key=frame.dataset.case, check=(pass,name)=>{if(!pass)errors.push([h,key,name])};
          const outer=box(frame),pic=box(frame.querySelector('.stream-picture'));
          const row=frame.querySelector('.wo-row'), top=frame.querySelector('.wo-top');
          const sound=frame.querySelector('.wo-sound'), speaker=sound.querySelector('button'), slider=sound.querySelector('input');
          const percentage=sound.querySelector('.stream-vol-readout');
          const hidden=key==='B'&&pic.width<246;
          const expected=key==='A'?120:Math.min(120,pic.width-(hidden?88:126));
          const input=box(slider),mute=box(speaker),bar=box(sound);
          check(Math.abs(input.width-expected)<.5&&input.height===44,'slider');
          check(box(percentage).width===(hidden?0:30),'percentage');
          check(Math.abs(pic.right-bar.right-12)<.5&&bar.left>=outer.left,'right edge and tile');
          if(key!=='A')check(bar.left>=pic.left+11.5,'leading inset');
          check(mute.width===44&&mute.height===44&&mute.top===input.top&&Math.abs(input.left-mute.right-8)<.5,'speaker');
          check(Math.abs(box(row).top-input.bottom-8)<.5&&top.hidden===(h<148),'W73 clearance');
          check(!row.hidden&&box(row).left>=pic.left&&box(row).right<=pic.right,'W72 row');
          for(const node of [speaker,slider]){
            const r=box(node);
            for(const x of [r.left+2,r.right-2])
              check(node.contains(document.elementFromPoint(x,r.top+22)),'hit '+node.className);
          }
          for(const value of [0,100,62]){
            slider.value=value;
            slider.dispatchEvent(new Event('input'));
            check(slider.getAttribute('aria-valuetext')===value+'%'&&percentage.textContent===value+'%','level');
            check(hidden||percentage.scrollWidth<=percentage.clientWidth,'percentage fits');
            check(Math.abs(box(slider).left-input.left)<.5&&box(slider).width===input.width,'slider stays still');
          }
          rows.push({native:${native},tile:outer.width,picture:pic.width,key,slider:input.width,percentage:!hidden,bar:bar.width,left:bar.left-pic.left,right:pic.right-bar.right});
        }
      }
      get('size').selectedIndex=0;get('tile').value='488';get('native').checked=false;
      get('size').dispatchEvent(new Event('change'));
      return {rows,errors};
    })()`);
    assert.deepEqual(result.errors,[],'W74 volume width '+tile+' native='+native);
    narrowVolumeBars.push(...result.rows);
  }
  assert.equal(narrowVolumeBars.length,180);

  // W75 · Check the temporary level at 0%, 62% and 100% in both button positions.
  assert.equal(await read("document.querySelector('#stream-level-touch .wo-example:has([data-case=C]) h3 em').textContent"),'Selected');
  await resize(1240);
  const levelTrials=[];
  for(const native of [false,true])for(const tile of [328,488,640]){
    const result=await read(`(()=>{
      const area=document.getElementById('stream-level-touch'), get=id=>area.querySelector('#wvl-'+id);
      const rows=[],errors=[], box=node=>node.getBoundingClientRect();
      get('native').checked=${native};
      get('tile').value=${tile};
      for(const option of get('size').options){
        const h=Number(option.value);
        get('size').value=h;get('size').dispatchEvent(new Event('change'));
        for(const frame of area.querySelectorAll('.wv-scene')){
          if(frame.dataset.case==='before')continue;
          frame.scrollIntoView({block:'center',behavior:'instant'});
          const key=frame.dataset.case, check=(pass,name)=>{if(!pass)errors.push([h,key,name])};
          const outer=box(frame),pic=box(frame.querySelector('.stream-picture'));
          const row=frame.querySelector('.wo-row'), top=frame.querySelector('.wo-top');
          const sound=frame.querySelector('.wo-sound'), speaker=sound.querySelector('button'), slider=sound.querySelector('input');
          const percentage=sound.querySelector('.stream-vol-readout');
          const hidden=pic.width<246;
          const expected=Math.min(120,pic.width-88);
          const input=box(slider),mute=box(speaker),bar=box(sound);
          check(Math.abs(input.width-expected)<.5&&input.height===44,'slider');
          check(box(percentage).width===(hidden?0:30),'percentage');
          check(Math.abs(pic.right-bar.right-12)<.5&&bar.left>=outer.left,'right edge and tile');
          check(bar.left>=pic.left+11.5,'leading inset');
          check(mute.width===44&&mute.height===44&&mute.top===input.top&&Math.abs(input.left-mute.right-8)<.5,'speaker');
          check(Math.abs(box(row).top-input.bottom-8)<.5&&top.hidden===(h<148),'W73 clearance');
          check(!row.hidden&&box(row).left>=pic.left&&box(row).right<=pic.right,'W72 row');
          for(const node of [speaker,slider]){
            const r=box(node);
            for(const x of [r.left+2,r.right-2])
              check(node.contains(document.elementFromPoint(x,r.top+22)),'hit '+node.className);
          }
          const volume=row.querySelector('[data-action="volume"]');
          const indicator=frame.querySelector('.wo-value');
          const target=key==='B'?volume.querySelector('.glass'):speaker;
          const original=box(target);
          for(const value of [0,100,62]){
            slider.value=value;
            slider.dispatchEvent(new Event('input'));
            check(slider.getAttribute('aria-valuetext')===value+'%'&&percentage.textContent===value+'%','level');
            check(Boolean(indicator?.offsetWidth)===(hidden&&key!=='A'),'temporary reading');
            if(indicator&&hidden){
              const valueBox=box(indicator);
              check(indicator.textContent===value+'%'&&indicator.getAttribute('aria-hidden')==='true','value text');
              check(valueBox.left>=original.left&&valueBox.right<=original.right,'digits fit');
              check(!target.querySelector('svg').getBoundingClientRect().width,'icon replaced');
            }
            check(volume.getAttribute('aria-label')==='Volume'&&speaker.getAttribute('aria-label')==='Mute stream sound','button names');
            check(Math.abs(box(target).x-original.x)<.5&&box(target).width===original.width,'button position');
            check(hidden||percentage.scrollWidth<=percentage.clientWidth,'percentage fits');
            check(Math.abs(box(slider).left-input.left)<.5&&box(slider).width===input.width,'slider stays still');
          }
          rows.push({native:${native},tile:outer.width,picture:pic.width,key,slider:input.width,percentage:!hidden,bar:bar.width,left:bar.left-pic.left,right:pic.right-bar.right});
        }
      }
      get('preview').checked=true;get('size').selectedIndex=0;get('tile').value='488';get('native').checked=false;
      get('size').dispatchEvent(new Event('change'));
      return {rows,errors};
    })()`);
    assert.deepEqual(result.errors,[],'W75 temporary percentage '+tile+' native='+native);
    levelTrials.push(...result.rows);
  }
  assert.equal(levelTrials.length,144);

  // W76 · Short single-stream stats, including the space above and below the video.
  assert.equal(await read("document.querySelector('#stream-stats-touch .wo-example:has([data-case=B]) h3 em').textContent"),'Selected');
  await resize(1240);
  const statsLayouts=[];
  for(const native of [false,true])for(const above of [false,true]){
    const result=await read(`(()=>{
      const area=document.getElementById('stream-stats-touch'),get=id=>area.querySelector('#wst-'+id);
      const rows=[],errors=[],box=node=>node.getBoundingClientRect();
      get('native').checked=${native};
      get('above').checked=${above};get('above').dispatchEvent(new Event('change'));
      for(const option of get('size').options){
        get('size').value=option.value;get('size').dispatchEvent(new Event('change'));
        for(const sample of area.querySelectorAll('.wo-example')){
          const frame=sample.querySelector('.wv-scene'),key=frame.dataset.case;
          if(key==='before')continue;
          const panel=sample.querySelector('.st-info'),scroller=panel.querySelector('.st-scroll');
          const picture=box(frame.querySelector('.stream-picture')),actions=box(frame.querySelector('.wo-row'));
          const stats=box(panel),view=box(scroller),people=box(sample.querySelector('.st-people'));
          const check=(pass,why)=>{if(!pass)errors.push([key,picture.width,why])};
          check(!panel.hidden&&view.height>0,'visible');
          check(Math.abs(picture.bottom-actions.bottom-4)<.5&&actions.height===44,'W70');
          check(frame.querySelector('.wo-top').hidden===(key==='B'),'labels');
          check(scroller.scrollWidth<=scroller.clientWidth+1,'horizontal fit');
          const values=[...scroller.querySelectorAll('b')];
          const whole=values.filter(v=>box(v).top>=view.top-.5&&box(v).bottom<=view.bottom+.5).length;
          if(key==='C'){
            check(whole>=3,'three rows');
            check(Math.abs(stats.top-people.top)<.5&&Math.abs(stats.width-people.width)<.5,'participant strip');
            check(${above}?stats.bottom<=picture.top-7.5:stats.top>=picture.bottom+7.5,'clear video');
            const close=box(panel.querySelector('button'));
            check(close.width>=44&&close.height>=44,'close');
            if(${native})check(stats.top>=box(sample.querySelector('.st-caption')).bottom,'caption');
          }else if(key==='B'){
            check(Math.abs(stats.top-picture.top-12)<.5&&Math.abs(actions.top-stats.bottom-8)<.5,'top and bottom');
          }
          scroller.scrollTop=scroller.scrollHeight;
          check(scroller.scrollTop>0&&box(values.at(-1)).bottom<=view.bottom+1,'last value');
          scroller.scrollTop=0;
          rows.push({native:${native},above:${above},key,picture:picture.width,height:picture.height,space:view.height,whole});
        }
      }
      get('size').selectedIndex=2;get('native').checked=get('above').checked=false;
      get('above').dispatchEvent(new Event('change'));get('size').dispatchEvent(new Event('change'));
      return {rows,errors};
    })()`);
    assert.deepEqual(result.errors,[],'W76 short stats '+native+' '+above);
    statsLayouts.push(...result.rows);
  }
  assert.equal(statsLayouts.length,72);

  // W77 · Close Stats while its top shortcut is hidden and the row may fold.
  await resize(1240);
  assert.equal(await read("document.querySelector('#stream-close-touch [data-case=B]').closest('.wo-example').querySelector('h3 em').textContent"),'Selected','W77 B');
  const statsDismissals=[];
  for(const native of [false,true])for(const silent of [false,true]){
    const result=await read(`(()=>{
      const area=document.getElementById('stream-close-touch'),get=id=>area.querySelector('#wsc-'+id);
      const rows=[],errors=[],box=node=>node.getBoundingClientRect();
      get('native').checked=${native};
      get('silent').checked=${silent};get('silent').dispatchEvent(new Event('change'));
      for(const option of get('size').options){
        get('size').value=option.value;get('size').dispatchEvent(new Event('change'));
        for(const sample of area.querySelectorAll('.wo-example')){
          const frame=sample.querySelector('.wv-scene'),key=frame.dataset.case;
          if(key==='before')continue;
          const panel=sample.querySelector('.st-info'),scroller=panel.querySelector('.st-scroll');
          const picture=box(frame.querySelector('.stream-picture')),actions=box(frame.querySelector('.wo-row'));
          const stats=box(panel),view=box(scroller),people=box(sample.querySelector('.st-people'));
          const check=(pass,why)=>{if(!pass)errors.push([key,picture.width,why])};
          check(!panel.hidden&&view.height>0,'visible');
          check(Math.abs(picture.bottom-actions.bottom-4)<.5&&actions.height===44,'W70');
          check(frame.querySelector('.wo-top').hidden,'labels');
          check(scroller.scrollWidth<=scroller.clientWidth+1,'horizontal fit');
          const values=[...scroller.querySelectorAll('b')];
          const whole=values.filter(v=>box(v).top>=view.top-.5&&box(v).bottom<=view.bottom+.5).length;
          const folded=picture.width<(6-Number(${native})-Number(${silent}))*44+12;
          const slot=frame.querySelector('.wo-row [data-action="stats"],.wo-row [data-action="more"]');
          const pressed=!folded||key==='B';
          check(slot.dataset.action===(pressed?'stats':'more'),'slot');
          check(slot.classList.contains('st-indicator')===(folded&&key==='A'),'indicator');
          if(pressed)check(slot.getAttribute('aria-pressed')==='true'&&slot.getAttribute('aria-controls')===panel.id,'pressed');
          check(Math.abs(stats.top-picture.top-12)<.5&&Math.abs(actions.top-stats.bottom-8)<.5,'vertical insets');
          check(Math.abs(stats.left-picture.left-12)<.5&&Math.abs(picture.right-stats.right-12)<.5,'horizontal insets');
          check(people.top>=picture.bottom&&getComputedStyle(sample.querySelector('.st-people')).visibility==='visible','people');
          const corner=frame.querySelector('.st-close');
          check(!!corner===(key==='C'&&folded),'close button');
          if(corner){
            const r=box(corner);
            check(r.width>=44&&r.height>=44&&r.bottom<=actions.top-7.5&&view.right<=r.left+.5,'corner clearance');
            check(corner.getAttribute('aria-label')==='Close stats','corner label');
          }
          const targets=[...frame.querySelectorAll('.wo-row button')],before=targets.map(box);
          scroller.scrollTop=scroller.scrollHeight;
          check(scroller.scrollTop>0&&box(values.at(-1)).bottom<=view.bottom+1,'last value');
          scroller.scrollTop=0;
          scroller.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
          check(panel.hidden&&!frame.querySelector('.wo-top').hidden&&document.activeElement===slot,'Escape and focus');
          check(slot.dataset.action===(folded?'more':'stats'),'restored control');
          targets.forEach((button,i)=>{
            const r=box(button);
            check(r.width>=44&&r.height>=44&&Math.abs(r.left-before[i].left)<.5&&Math.abs(r.top-before[i].top)<.5,'fixed targets');
          });
          frame.querySelector('.wo-top button').click();
          check(!panel.hidden&&document.activeElement===scroller,'reopen');
          rows.push({folded,native:${native},silent:${silent},key,picture:picture.width,height:picture.height,space:view.height,whole});
        }
      }
      get('size').selectedIndex=0;get('native').checked=get('silent').checked=false;
      get('silent').dispatchEvent(new Event('change'));get('size').dispatchEvent(new Event('change'));
      return {rows,errors};
    })()`);
    assert.deepEqual(result.errors,[],'W77 Stats dismissal '+native+' '+silent);
    statsDismissals.push(...result.rows);
  }
  assert.equal(statsDismissals.length,72);

  // W78 · The quality reading opens Stats in A and only when folded in C.
  await resize(1240);
  assert.equal(await read("document.querySelector('#stream-quality-touch [data-case=A]').closest('.wo-example').querySelector('h3 em').textContent"),'Selected','W78 A');
  const qualityLayouts=[];
  for(const native of [false,true])for(const silent of [false,true])for(const sampleSignal of [0,1,2]){
    const result=await read(`(()=>{
      const area=document.getElementById('stream-quality-touch'),get=id=>area.querySelector('#wsq-'+id);
      const rows=[],errors=[],box=node=>node.getBoundingClientRect();
      get('native').checked=${native};get('silent').checked=${silent};
      const signal=${sampleSignal};
      for(const option of get('size').options){
        get('size').value=option.value;get('signal').selectedIndex=signal;get('long').checked=signal===1;
        get('size').dispatchEvent(new Event('change'));
        for(const frame of area.querySelectorAll('.wv-scene')){
          const key=frame.dataset.case;
          if(key.includes('-wide'))continue;
          const picture=box(frame.querySelector('.stream-picture')),actions=box(frame.querySelector('.wo-row'));
          const chip=frame.querySelector('.wsq-chip'),face=box(chip),name=frame.querySelector('.wsq-name');
          const live=box(frame.querySelector('.wo-live')),folded=picture.width<(6-Number(${native})-Number(${silent}))*44+12;
          const direct=key==='A'||key==='before'||(key==='C'&&folded);
          const check=(pass,why)=>{if(!pass)errors.push([key,picture.width,signal,why])};
          check(chip.matches('button')===direct,'semantics');
          check(!!frame.querySelector('[data-action=more]')===folded,'row');
          check(frame.getAttribute('aria-label').includes(get('signal').value),'full reading');
          check(Math.abs(face.right-picture.right+12)<.5&&Math.abs(face.top+face.height/2-picture.top-26)<.5,'alignment');
          check(Math.abs(live.top+live.height/2-picture.top-26)<.5,'LIVE');
          const visible=!name.hidden;
          if(visible)check(box(name).right<=face.left-7.5,'name clearance');
          if(key!=='before'){
            check(visible&&box(name).width>28,'name');
            check(chip.lastElementChild.scrollWidth<=chip.lastElementChild.clientWidth+1,'no clipped quality');
          }
          if(direct&&key!=='before'){
            const after=getComputedStyle(chip,'::after');
            const w=parseFloat(after.width),h=parseFloat(after.height);
            check(h>=44&&w>=44,'tap dimensions '+w+' x '+h);
            check(Math.abs(picture.right-face.right-(w-face.width)/2-6)<.5,'right edge');
            check(actions.top-(face.top+face.height/2+h/2)>=7.5,'clear actions');
            const caption=frame.closest('.wo-example').querySelector('.st-caption');
            if(caption)check(box(caption).bottom<=face.top+face.height/2-h/2,'caption');
            check(chip.getAttribute('aria-label').includes('Open stats'),'name of button');
          }
          rows.push({native:${native},silent:${silent},signal,key,picture:picture.width,folded,direct,
            quality:chip.textContent,name:visible?box(name.firstElementChild).width:0});
        }
      }
      return {rows,errors};
    })()`);
    assert.deepEqual(result.errors,[],'W78 quality '+native+' '+silent);
    qualityLayouts.push(...result.rows);
  }
  await read(`(()=>{
    const get=id=>document.getElementById('wsq-'+id);
    get('size').selectedIndex=1;get('signal').selectedIndex=0;
    get('native').checked=get('silent').checked=get('long').checked=false;
    get('size').dispatchEvent(new Event('change'));
  })()`);
  assert.equal(qualityLayouts.length,288);

  // W79 · Preserve the Stats action and test name and reading fit separately.
  await resize(1240);
  assert.equal(await read("document.querySelector('#stream-fit-touch [data-case=A]').closest('.wo-example').querySelector('h3 em').textContent"),'Selected','W79 A');
  const readingLayouts=[];
  for(const native of [false,true])for(const silent of [false,true])for(const sampleSignal of [0,1,2,3,4,5]){
    const result=await read(`(()=>{
      const area=document.getElementById('stream-fit-touch'),get=id=>area.querySelector('#wsf-'+id);
      const rows=[],errors=[],box=node=>node.getBoundingClientRect();
      get('native').checked=${native};get('silent').checked=${silent};
      const signal=${sampleSignal};
      for(const option of get('size').options){
        get('size').value=option.value;get('signal').selectedIndex=signal;get('person').selectedIndex=[1,0,3,4,2,0][signal];
        get('size').dispatchEvent(new Event('change'));
        for(const frame of area.querySelectorAll('.wv-scene')){
          const key=frame.dataset.case;
          if(key.includes('-wide'))continue;
          const picture=box(frame.querySelector('.stream-picture')),actions=box(frame.querySelector('.wo-row'));
          const chip=frame.querySelector('.wsq-chip'),face=box(chip),name=frame.querySelector('.wsq-name');
          const live=box(frame.querySelector('.wo-live')),folded=picture.width<(6-Number(${native})-Number(${silent}))*44+12;
          const check=(pass,why)=>{if(!pass)errors.push([key,picture.width,signal,why])};
          check(chip.matches('button')&&chip.getAttribute('aria-controls')==='wsf-panel-'+key,'Stats opener');
          check(!!frame.querySelector('[data-action=more]')===folded,'row');
          check(frame.getAttribute('aria-label').includes(get('signal').value),'full reading');
          check(Math.abs(face.right-picture.right+12)<.5&&Math.abs(face.top+face.height/2-picture.top-26)<.5,'alignment');
          check(Math.abs(live.top+live.height/2-picture.top-26)<.5,'LIVE');
          const visible=!name.hidden;
          if(visible)check(box(name).right<=face.left-7.5,'name clearance');
          const text=name.firstElementChild,value=chip.querySelector('span');
          if(key==='A')check(visible&&(box(text).width>=43.5||text.scrollWidth<=text.clientWidth),'readable name');
          if(value)check(value.scrollWidth<=value.clientWidth+1,'no clipped quality');
          if(signal===2&&key!=='before')check(chip.textContent.includes('0 fps'),'zero fps');
          if(signal===5)check(chip.textContent==='Stats'&&!chip.querySelector('i'),'no data');
          if(key==='B'&&signal===1)check(chip.textContent.includes('1440p144'),'fps retained');
          if(key==='C'&&signal===1&&picture.width<=232)check(!!chip.querySelector('svg'),'chart');
          if(signal===1&&key==='A'){
            if(picture.width===188)check(chip.textContent==='1440p','tier');
            if(picture.width===232)check(chip.textContent==='1440p144','tier and fps');
            if(picture.width===328)check(chip.textContent===get('signal').value,'full');
          }
          const after=getComputedStyle(chip,'::after');
          const w=parseFloat(after.width),h=parseFloat(after.height);
          check(h>=44&&w>=44,'tap dimensions '+w+' x '+h);
          check(Math.abs(picture.right-face.right-(w-face.width)/2-6)<.5,'right edge');
          check(actions.top-(face.top+face.height/2+h/2)>=7.5,'clear actions');
          const caption=frame.closest('.wo-example').querySelector('.st-caption');
          if(caption)check(box(caption).bottom<=face.top+face.height/2-h/2,'caption');
          check(chip.getAttribute('aria-label').includes('Open stats'),'name of button');
          rows.push({native:${native},silent:${silent},signal,key,picture:picture.width,folded,
            quality:chip.textContent,name:visible?box(name.firstElementChild).width:0});
        }
      }
      return {rows,errors};
    })()`);
    assert.deepEqual(result.errors,[],'W79 reading '+native+' '+silent);
    readingLayouts.push(...result.rows);
  }
  await read(`(()=>{
    const get=id=>document.getElementById('wsf-'+id);
    get('size').selectedIndex=0;get('signal').selectedIndex=1;get('person').selectedIndex=0;
    get('native').checked=get('silent').checked=false;
    get('size').dispatchEvent(new Event('change'));
  })()`);
  assert.equal(readingLayouts.length,576);

  // W80 · Before decoding, an advertised codec is the only possible format hint.
  await resize(1240);
  assert.equal(await read("document.querySelector('#stream-start-touch [data-case=A]').closest('.wo-example').querySelector('h3 em').textContent"),'Selected','W80 A');
  const startupLayouts=[];
  for(const native of [false,true])for(const silent of [false,true])for(let index=0;index<6;index++){
    const result=await read(`(()=>{
      const area=document.getElementById('stream-start-touch'),get=id=>area.querySelector('#wsi-'+id);
      const rows=[],errors=[],box=node=>node.getBoundingClientRect();
      get('native').checked=${native};get('silent').checked=${silent};
      get('size').selectedIndex=${index};
      get('person').selectedIndex=${native}?(${silent}?4:3):(${silent}?1:0);
      get('size').dispatchEvent(new Event('change'));
      for(const source of get('codec').options){
        get('codec').value=source.value;
        for(let phase=0;phase<4;phase++){
          get('phase').selectedIndex=phase;get('phase').dispatchEvent(new Event('change'));
          for(const frame of area.querySelectorAll('.wv-scene')){
            const key=frame.dataset.case;
            if(key.endsWith('-wide'))continue;
            const check=(pass,why)=>{if(!pass)errors.push([key,source.value,phase,why])};
            const picture=box(frame.querySelector('.stream-picture')),actions=box(frame.querySelector('.wo-row'));
            const chip=frame.querySelector('.wsq-chip'),name=frame.querySelector('.wsq-name b');
            const panel=frame.querySelector('.st-scroll'),label=chip.getAttribute('aria-label');
            const absent=key==='before'&&!phase&&!source.value;
            check(chip.hidden===absent,'availability');
            check(frame.classList.contains('is-starting')===!phase,'waiting state');
            check(!chip.querySelector('i')===(phase<2),'decode dot');
            if(phase===0){
              check(!/720p|fps|1280/.test(label+panel.textContent+chip.textContent),'no invented reading');
              check(panel.textContent.includes('Waiting for video'),'pending panel');
              if(source.value)check(panel.textContent.includes('advertised codec'+source.value),'advertised');
              if(key==='A')check(!!chip.querySelector('use')&&!chip.textContent,'chart');
              if(key==='B')check(chip.textContent==='Stats','label');
              if(key==='C')check(chip.textContent===(source.value?source.value+'…':'Stats'),'pending codec');
            }
            if(phase===1)check(chip.textContent==='720p'&&!panel.textContent.includes('fps'),'first frame');
            if(phase===2)check(label.includes('720p60'),'measured');
            if(phase===3)check(chip.textContent.includes('0 fps'),'stalled');
            if(!absent){
              const face=box(chip),after=getComputedStyle(chip,'::after');
              const w=parseFloat(after.width),h=parseFloat(after.height);
              check(chip.matches('button')&&label.includes('Open stats'),'button');
              check(h>=44&&w>=44&&face.height===28,'size');
              check(Math.abs(face.right-picture.right+12)<.5&&Math.abs(face.top+14-picture.top-26)<.5,'alignment');
              check(box(name.parentElement).right<=face.left-7.5,'name gap');
              check(box(name).width>=43.5||name.scrollWidth<=name.clientWidth,'name width');
              check(actions.top-(face.top+14+h/2)>=7.5,'playback clearance');
              const caption=frame.closest('.wo-example').querySelector('.st-caption');
              if(caption)check(box(caption).bottom<=face.top+14-h/2-7.5,'caption');
            }
            rows.push({native:${native},silent:${silent},picture:picture.width,key,codec:source.value,phase,
              reading:absent?null:chip.textContent||'chart',button:box(chip).width,name:box(name).width});
          }
        }
      }
      return {rows,errors};
    })()`);
    assert.deepEqual(result.errors,[],'W80 startup '+native+' '+silent+' '+index);
    startupLayouts.push(...result.rows);
  }
  await read(`(()=>{
    const get=id=>document.getElementById('wsi-'+id);
    get('size').selectedIndex=2;get('codec').selectedIndex=get('phase').selectedIndex=get('person').selectedIndex=0;
    get('native').checked=get('silent').checked=false;get('size').dispatchEvent(new Event('change'));
  })()`);
  assert.equal(startupLayouts.length,1152);

  // W81 · Sound on two equal desktop touch streams.
  assert.equal(await read("document.querySelector('#duo-volume-touch [data-duo=B] h3 em').textContent"),'Selected','W81 B');
  await resize(1240);
  const duoVolume = await read(`(()=>{
    const root=document.getElementById('duo-volume-touch'), el=id=>root.querySelector('#wd-'+id);
    const errors=[], rows=[], rect=node=>node.getBoundingClientRect();
    for(const width of [232,260,288,328,390,509,510,640]){
      for(const native of [false,true])for(const stack of [false,true])for(const tracks of ['both','one','none']){
        el('reset').click();
        el('width').value=width;
        el('native').checked=native;
        el('stack').checked=stack;
        el('audio').value=tracks;
        el('width').dispatchEvent(new Event('change',{bubbles:true}));
        for(const card of root.querySelectorAll('[data-duo]')){
          const mode=card.dataset.duo, pics=[...card.querySelectorAll('.wv-scene')];
          const expect=(ok,issue)=>{if(!ok&&errors.length<12)errors.push([width,native,stack,tracks,mode,issue])};
          const [a,b]=pics.map(rect);
          expect(Math.abs(a.width-width)<.5&&a.width===b.width&&a.height===b.height,'equal pictures');
          expect(stack?a.left===b.left&&b.top-a.bottom===10:a.top===b.top&&b.left-a.right===10,'alignment');
          expect(card.querySelectorAll('.wd-switch').length===({both:2,one:1,none:0})[tracks],'sound switches');
          expect(card.querySelectorAll('[aria-pressed=true]').length===(tracks==='none'?0:1),'single source');
          if(mode==='now')continue;
          const range=card.querySelector('input');
          expect(Boolean(range)===(mode!=='A'&&tracks!=='none'),'only B and C have a slider');
          if(range)expect(rect(range).width===120&&rect(range).height===44,'slider');
          if(range&&mode==='B'){
            expect(Math.abs(a.bottom-rect(range).bottom-56)<.5,'slider clearance');
            expect(rect(range.parentElement).left>=a.left+11.5&&Math.abs(a.right-rect(range.parentElement).right-12)<.5,'bar bounds');
            expect(pics[0].querySelector('.wd-top').hidden===(a.height<148),'top labels');
          }
          if(range&&mode==='C')expect(Math.abs(rect(range).top-b.bottom-8)<.5,'shared gap');
          for(const [i,pic] of pics.entries()){
            const r=rect(pic), buttons=[...pic.querySelectorAll('.wd-right .wa-action')], toggle=pic.querySelector('.wd-switch');
            expect(buttons.length===3-Number(native)+Number(mode==='B'&&i===0&&tracks!=='none'),'action count');
            if(toggle)expect(rect(toggle).right<=rect(buttons[0]).left+.5,'switch clearance');
            expect(Math.abs(r.right-rect(buttons.at(-1).firstElementChild).right-12)<.5,'right edge');
            for(const button of toggle?[toggle,...buttons]:buttons){
              const t=rect(button), face=rect(button.firstElementChild);
              expect(t.height===44&&t.width>=44&&face.height===28,'targets');
              expect(Math.abs(r.bottom-t.top-48)<.5&&Math.abs(r.bottom-face.top-40)<.5,'centre');
            }
          }
          rows.push({width,native,stack,tracks,mode,slider:range?rect(range).width:0});
        }
      }
    }
    el('reset').click();
    return {errors,rows};
  })()`);
  assert.deepEqual(duoVolume.errors,[],'W81 volume on equal streams');
  assert.equal(duoVolume.rows.length,288);

  // W82 · Compare the text on two game audio switches at the same width.
  assert.equal(await read("document.querySelector('#duo-switch-touch [data-sound=B] h3 em').textContent"),'Selected','W82 B');
  await resize(1240);
  const duoSwitches=await read(`(()=>{
    const root=document.getElementById('duo-switch-touch'), field=id=>root.querySelector('#wsw-'+id);
    const rect=node=>node.getBoundingClientRect(), rows=[], errors=[];
    const labels=button=>button.textContent;
    const step=button=>!labels(button)?0:labels(button).includes(' ')?2:1;
    field('reset').click();
    for(const width of [232,260,288,328,390,509,510,640]){
      for(const native of [false,true])for(const stack of [false,true])for(const audio of ['both','one','none']){
        field('width').value=width;
        field('native').checked=native;
        field('stack').checked=stack;
        field('audio').value=audio;
        field('width').dispatchEvent(new Event('change',{bubbles:true}));
        let available=[];
        for(const mode of ['A','B','C']){
          const card=root.querySelector('[data-sound='+mode+']');
          const pics=[...card.querySelectorAll('.wv-scene')], buttons=[...card.querySelectorAll('.wd-switch')];
          const expect=(ok,issue)=>{if(!ok&&errors.length<10)errors.push([width,native,stack,audio,mode,issue])};
          const [a,b]=pics.map(rect);
          expect(a.width===width&&b.width===width&&a.height===b.height,'picture width');
          expect(stack?a.left===b.left&&b.top-a.bottom===10:a.top===b.top&&b.left-a.right===10,'pair alignment');
          expect(buttons.length===({both:2,one:1,none:0})[audio],'audio tracks');
          const on=card.querySelector('[aria-pressed=true]');
          expect(Boolean(on)===(audio!=='none'),'active switch');
          expect(card.querySelectorAll('.wd-volume').length===Number(Boolean(on)),'one volume');
          const gaps=[];
          for(const button of buttons){
            const pic=button.closest('.wv-scene'), r=rect(pic), target=rect(button), face=rect(button.firstElementChild);
            const gap=rect(pic.querySelector('.wd-right')).left-target.right;
            gaps.push(gap);
            expect(gap>=7.5||(width===232&&!native&&step(button)===0&&Math.abs(gap)<.5),'tap clearance '+gap);
            expect(target.height===44&&target.width>=44&&face.height===28,'tap area');
            expect(Math.abs(face.left-r.left-12)<.5&&Math.abs(r.bottom-face.top-40)<.5,'switch position');
            expect(Math.abs(r.right-rect(pic.querySelector('.wd-right .wa-action:last-child .glass')).right-12)<.5,'fullscreen');
            expect(button.getAttribute('aria-label').endsWith('game audio'),'name');
          }
          if(mode==='A')available=buttons.map(step);
          const shortest=Math.min(...available);
          if(mode==='B')expect(buttons.every(button=>step(button)===shortest),'matched labels');
          if(mode==='C')expect(buttons.every(button=>step(button)===(shortest===2?2:0)),'icons');
          if(audio==='both'&&width===328&&!native){
            const expected={A:'Mute/Listen to game',B:'Mute/Listen',C:'/'};
            expect(buttons.map(labels).join('/')===expected[mode],'default pair');
          }
          if(width>=390)expect(buttons.every(button=>step(button)===2),'restore full label');
          rows.push({width,native,stack,audio,mode,labels:buttons.map(labels),gaps});
        }
      }
    }
    field('reset').click();
    return {errors,rows};
  })()`);
  assert.deepEqual(duoSwitches.errors,[],'W82 fitted sound labels');
  assert.equal(duoSwitches.rows.length,288);

  // W83 · Only the Volume face changes. W82 determines both left labels.
  await resize(1240);
  const duoIcons=await read(`(()=>{
    const root=document.getElementById('duo-volume-icon'), field=id=>root.querySelector('#wvi-'+id);
    const rect=node=>node.getBoundingClientRect(), rows=[], errors=[];
    field('reset').click();
    for(const width of [232,260,288,328,390,509,510,640]){
      for(const native of [false,true])for(const stack of [false,true])for(const audio of ['both','one','none']){
        field('width').value=width;
        field('native').checked=native;
        field('stack').checked=stack;
        field('audio').value=audio;
        field('width').dispatchEvent(new Event('change',{bubbles:true}));
        let baseline;
        for(const mode of ['A','B','C']){
          const card=root.querySelector('[data-volume-icon='+mode+']');
          const expect=(ok,issue)=>{if(!ok&&errors.length<8)errors.push([width,native,stack,audio,mode,issue])};
          const switches=[...card.querySelectorAll('.wd-switch')], labels=switches.map(b=>b.textContent);
          const controls=[...card.querySelectorAll('.wd-volume')], button=controls[0];
          expect(controls.length===Number(audio!=='none'),'audible source only');
          expect(switches.length===({both:2,one:1,none:0})[audio],'sound switches');
          if(!button){rows.push({width,native,stack,audio,mode,labels});continue}
          const pic=rect(button.closest('.wv-scene')), target=rect(button), face=rect(button.firstElementChild);
          const right=pic.right-face.right, bottom=pic.bottom-face.bottom;
          const signature=JSON.stringify([labels,right,bottom]);
          if(mode==='A')baseline=signature;
          expect(signature===baseline,'matching alignment and labels');
          expect(target.width===44&&target.height===44&&face.width===32&&face.height===28,'size');
          expect(Math.abs(right-56)<.5&&Math.abs(bottom-12)<.5,'slot before fullscreen');
          expect(button.getAttribute('aria-expanded')==='false'&&button.getAttribute('aria-label')==='Mara game volume','accessible opener');
          expect(switches[0].getAttribute('aria-pressed')==='true'&&switches[0].querySelector('use').getAttribute('href')==='#wv-vol','sound on');
          if(width===260&&!native)expect(labels.every(label=>!label),'icon fallback');
          if(mode==='C'){
            const digits=button.querySelector('.wd-digits');
            for(const level of ['0','65','100']){
              digits.textContent=level+'%';
              expect(digits.scrollWidth<=digits.clientWidth+1&&rect(digits).width<=face.width-2,'percentage fits');
            }
          }else{
            expect(button.querySelector('use').getAttribute('href')===(mode==='B'?'#wv-sliders':'#wv-vol'),'volume glyph');
          }
          rows.push({width,native,stack,audio,mode,labels,right,bottom});
        }
      }
    }
    field('reset').click();
    return {errors,rows};
  })()`);
  assert.deepEqual(duoIcons.errors,[],'W83 volume faces');
  assert.equal(duoIcons.rows.length,288);

  // The Unsent trials use metadata only. Exercise the longest list in each layout.
  for (const width of [320, 1240]) {
    await resize(width);
    for (const option of ['A', 'B', 'C']) {
      const state = await read(`(() => {
        const demo = document.querySelector('#file-example');
        const select = document.querySelector('#file-variant');
        document.querySelector('#file-count').value = '16';
        select.value = '${option}';
        select.dispatchEvent(new Event('change'));
        const visible = () => [...demo.querySelectorAll('.file-line button')].filter(b => b.offsetHeight);
        const before = visible().length;
        const toggle = demo.querySelector('button[aria-expanded]');
        toggle.click();
        const files = visible();
        files.at(-1).click();
        const result = [before, files.length, Math.min(...files.map(b => b.offsetHeight)),
          demo.scrollWidth <= demo.clientWidth, demo.querySelector('.file-note').textContent.includes('Route 15.pdf')];
        toggle.click();
        return [...result, visible().length];
      })()`);
      const initial = option === 'A' ? 3 : 0;
      assert.deepEqual(state, [initial, 16, width === 320 ? 44 : 28, true, true, initial]);
    }
  }
  // Escape cancels just the pending action. The next Escape closes Unsent.
  const escape = async () => {
    for (const type of ['keyDown', 'keyUp']) {
      await page.send('Input.dispatchKeyEvent', {type, key:'Escape', code:'Escape', windowsVirtualKeyCode:27});
    }
    await read('new Promise(resolve => requestAnimationFrame(() => resolve(true)))');
  };
  for (const width of [320, 1240]) {
    await resize(width);
    for (const variant of ['A', 'B', 'C']) {
      for (const count of [0, 1, 16]) {
        await read(`(() => {
          document.querySelector('#confirm-variant').value = '${variant}';
          document.querySelector('#confirm-count').value = '${count}';
          document.querySelector('#try-unsent').click();
          const actions = document.querySelector('#trial-unsent .unsent-acts');
          const opener = ${count} ? actions.firstElementChild : actions.lastElementChild;
          opener.focus();
        })()`);
        // Opening a nested dialog needs a distinct user activation for its own Escape.
        for (const type of ['keyDown', 'keyUp']) {
          await page.send('Input.dispatchKeyEvent', {type, key:'Enter', code:'Enter', windowsVirtualKeyCode:13,
            ...(type === 'keyDown' ? {text:'\r'} : {})});
        }
        const state = await read(`(async () => {
          await Promise.allSettled(document.getAnimations().filter(a => Number.isFinite(a.effect?.getComputedTiming().endTime)).map(a => a.finished));
          const cancel = document.querySelector('.unsent-dialog .confirm-cancel');
          const host = cancel.closest('dialog');
          const rect = cancel.getBoundingClientRect();
          return [document.activeElement === cancel, cancel.nextElementSibling.textContent,
            rect.height, host.scrollWidth <= host.clientWidth + 1,
            cancel.contains(document.elementFromPoint(rect.x + rect.width/2, rect.y + rect.height/2))];
        })()`);
        assert.deepEqual(state, [true, count ? 'Send text only' : 'Discard', width === 320 ? 44 : 28, true, true],
          JSON.stringify({ width, variant, count, state }));
        await escape();
        assert.deepEqual(await read('[document.querySelector("#trial-unsent").open, !!document.querySelector(".unsent-dialog .confirm-cancel"),document.activeElement.textContent.slice(0,20)]'),
          [true, false, count ? 'Send text only' : 'Discard'], JSON.stringify({ width, variant, count }));
        await escape();
        assert.equal(await read('document.querySelector("#trial-unsent").open'), false);
      }
    }
  }
  for (const width of [320, 1240]) {
    await resize(width);
    for (const option of ['A', 'B', 'C']) {
      const state = await read(`(() => {
        const form = document.querySelector('#edit-example form');
        const input = form.querySelector('textarea');
        const set = (id, value) => {
          const el = document.getElementById(id);
          el.value = value;
          el.dispatchEvent(new Event('change'));
        };
        set('edit-placement', '${option}');
        input.focus();
        const outlines = [form, input].filter(el => getComputedStyle(el).outlineWidth === '2px');
        const states = ['off', 'on'].map(preference => {
          set('edit-keys', preference);
          const cancel = form.querySelector('.ghost').getBoundingClientRect();
          const save = form.querySelector('.btn-accent').getBoundingClientRect();
          return [save.x, save.left - cancel.right, save.top - cancel.top, cancel.height, save.height,
            form.querySelector('.edit-hint').offsetWidth > 0, form.scrollWidth <= form.clientWidth + 1];
        });
        set('edit-keys', 'off');
        return [outlines.length, states];
      })()`);
      const h = width === 320 ? 44 : 28;
      const x = state[1][0][0];
      assert.deepEqual(state, [1, [[x,8,0,h,h,false,true], [x,8,0,h,h,true,true]]],
        JSON.stringify({ width, option, state }));
    }
  }
  // Exercise the phone Return examples with the editor at its narrowest width.
  await resize(320);
  const returnKey = async (modifiers = 0) => {
    for (const type of ['keyDown', 'keyUp']) {
      await page.send('Input.dispatchKeyEvent', { type, key:'Enter', code:'Enter', windowsVirtualKeyCode:13,
        modifiers, ...(type === 'keyDown' ? {text:'\r'} : {}) });
    }
  };
  for (const variant of ['A', 'B', 'C']) {
    const initial = await read(`(() => {
      const select = document.querySelector('#return-variant');
      select.value = '${variant}';
      select.dispatchEvent(new Event('change'));
      const field = document.querySelector('#return-example textarea');
      field.focus();
      field.setSelectionRange(5, 5);
      return field.value;
    })()`);
    const state = () => read(`(() => {
      const field = document.querySelector('#return-example textarea');
      return [field.form.hidden, field.value, document.querySelector('#return-original').textContent];
    })()`);
    await returnKey();
    if (variant === 'B') {
      const split = initial.slice(0, 5) + '\n' + initial.slice(5);
      assert.deepEqual(await state(), [false, split, 'Eight works for me.']);
      await returnKey(2); // Ctrl+Enter on an attached keyboard.
      assert.deepEqual(await state(), [true, split, split]);
    } else {
      assert.deepEqual(await state(), [true, initial, initial]);
    }
  }
  for (const variant of ['A', 'B', 'C']) {
    const initial = await read(`(() => {
      const select = document.querySelector('#compose-variant');
      select.value = '${variant}';
      select.dispatchEvent(new Event('change'));
      const field = document.querySelector('#compose-example textarea');
      field.focus();
      field.setSelectionRange(field.value.length, field.value.length);
      return field.value;
    })()`);
    await returnKey();
    if (variant === 'B') {
      assert.equal(await read('document.activeElement.value'), initial + '\n');
      await returnKey(2);
    }
    assert.deepEqual(await read(`[document.activeElement.value,document.querySelector('#compose-example button').disabled,
      document.querySelector('#compose-result').textContent]`), ['',true,'Local preview · ' + initial]);
  }
  await read('document.querySelector(".join-options button").focus()');
  await page.send('Input.dispatchKeyEvent', { type:'keyDown', key:'ArrowDown', windowsVirtualKeyCode:40 });
  assert.equal(await read('document.activeElement.getAttribute("aria-checked")'), 'true');
  assert.equal(await read('document.querySelector(".join-actions .btn-accent").textContent'), 'Listen only');
  await read('document.querySelector("#open").focus(); document.querySelector("#open").click()');
  assert.equal(await read('document.activeElement.value'), 'keep');
  await page.send('Input.dispatchKeyEvent', { type:'keyDown', key:'Escape', windowsVirtualKeyCode:27 });
  assert.equal(await read('document.activeElement.id'), 'open');
  await page.send('Emulation.setTouchEmulationEnabled', { enabled:true });
  await page.send('Emulation.setDeviceMetricsOverride', {
    width:844, height:390, screenWidth:844, screenHeight:390, deviceScaleFactor:1, mobile:true,
  });
  await read("document.getElementById('density').dispatchEvent(new Event('change'))");
  await settle();
  assert.deepEqual(await read(`(() => {
    return [document.body.dataset.layout, ...['.mic-test-toggle','.sel select','.join-actions button']
      .map(s=>document.querySelector(s).offsetHeight)];
  })()`), ['phone',44,44,44]);
  console.log('PASS library · ' + (components ? '' : '9 themes × 5 widths × 2 densities, ') +
    'landscape touch controls, radio keys and dialog focus');
}
try {
  await checkLibrary();
} finally {
  await page.close();
}
