// Real RoomMedia playback DOM and client styles, with the receiver paused
// before negotiation so every reading and picture size is deterministic.
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { installCleanup, startDevUi } from '../dev-ui.mjs';

installCleanup();
const host = await startDevUi({ binary:process.env.NOISE_TEST_SERVER_BINARY, port:0, seed:'demo', sessionFile:false, log:()=>{} });
try {
  const b = await launchBrowser({label:'playback-controls',disableGpu:true,profileRoot:host.profiles});
  try {
    await b.send('Emulation.setDeviceMetricsOverride',{width:1450,height:900,mobile:false,deviceScaleFactor:1.5});
    await b.send('Emulation.setTouchEmulationEnabled',{enabled:true,maxTouchPoints:3});
    await b.navigate(host.origin + '/client/');
    await b.evaluate(`(async () => {
      const {RoomMedia} = await import('/client/room-media.mjs');
      const {fitPlaybackControls} = await import('/client/streaming.mjs');
      const stage = document.createElement('section');
      stage.className = 'voice-stage is-stream-focus';
      stage.style.cssText = 'position:fixed;inset:0;display:block;z-index:5000';
      document.body.append(stage);
      const tiles = document.createElement('div');
      stage.append(tiles);
      const members = new Map([[1,'Maximilian Anderson'],[2,'Noor']]);
      const tracks = [...members.keys()].flatMap(id => [
        {track:id,member_id:id,kind:'video',codec:'av1',game_audio_track:id+10},
        {track:id+10,member_id:id,kind:'audio',audio_kind:'game',codec:'opus'}]);
      const m = Object.assign(Object.create(RoomMedia.prototype),{
        stage,tiles,notice:document.createElement('div'),nextLegSeq:0,watching:new Map(),blocked:new Set(),
        memberPipes:new Map(), rooms:new Map([[1,{name:'Studio',members,tracks}]]),
        memberBadge:() => document.createElement('span'), redraw:()=>{}, decodeState:()=>new Promise(()=>{}),
        onStreamMore:(_,entries) => { window.moreItems = entries; },
        setStageView:()=>{throw Error('Control promoted a picture')},
      });
      function add(i) {
        m.watch(1,tracks[i*2]);
        const view = [...m.watching.values()][i];
        view.figure.querySelector('.stream-connecting').remove();
        return view;
      }
      const a = add(0);
      function size(view,w) {
        view.figure.style.cssText='width:'+w+'px;height:'+(w*9/16)+'px';
        fitPlaybackControls(m);
      }
      const box = el => el.getBoundingClientRect();
      const visible = el => el.checkVisibility();
      const key = () => document.activeElement.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true,cancelable:true}));
      const row = view => [...view.actions.children].filter(visible);
      const check = (ok,why) => { if (!ok) throw Error(why) };
      function hear(view) {
        m.game = {view,audio:document.createElement('audio')};
        for (const other of m.watching.values()) m.paintSpeaker(other);
        fitPlaybackControls(m);
      }
      hear(a);
      Object.assign(window,{stage,m,a,size,add,key,box,visible,row,check,hear});
      await document.fonts.ready;
    })()`);
    const single = await b.evaluate(`(() => {
      const report = [];
      for (const w of [188,207,208,231,232,245,246,260,275,276,312,328,510,540,640]) {
        size(a,w);
        const r = box(a.picture), bar = box(a.actions), quality = box(a.chip);
        const btns = row(a);
        const desc = w+' '+btns.map(b=>b.getAttribute('aria-label')+' '+box(b).width+'x'+box(b).height);
        check(Math.abs(r.width-w)<.5, 'picture geometry '+r.width+' at '+w);
        check(btns.length === (w<232 ? 4 : w<510 ? 5 : 4), 'fold '+desc);
        check(btns.every(b=>box(b).height===44 && box(b).width>=44 && b.contains(document.elementFromPoint(box(b).left+2,box(b).top+3))), 'hit '+desc);
        check(bar.left>=r.left+5.5 && Math.abs(r.bottom-bar.bottom-4)<.5 && Math.abs(r.right-bar.right-6)<.5,'row '+desc);
        check(quality.width>=44 && quality.height===44 && Math.abs(r.right-quality.right-6)<.5,'quality '+w);
        check(a.chip.getAttribute('aria-label').includes('No reading yet') && visible(a.chip.querySelector('.touch-chart')),'pending '+w);
        if (w<510) a.volBtn.click();
        const slider = box(a.volSlider), mute = box(a.speaker), vol = box(a.volumeBox);
        const sw = w<510 ? Math.min(w-88,120) : Math.min(w-420,120);
        check(slider.width===sw && slider.height===44 && mute.width===44 && slider.left-mute.right===8,'slider '+w+' '+JSON.stringify(slider));
        check(vol.left >= r.left+11.5 && (w<510 ? bar.top-slider.bottom >= 7.5 : bar.left-vol.right>=7.5),'level clearance '+w+' '+JSON.stringify(vol));
        check(visible(a.volReadout)===(w>=246),'number '+w);
        if(w<510) {
          check(document.activeElement===a.volSlider && visible(a.chip)===(r.height>=148),'labels '+w);
          a.volSlider.value = w % 2 ? '35' : '65';
          a.volSlider.dispatchEvent(new Event('input'));
          check(m.game.audio.volume === Number(a.volSlider.value) / 100, 'game audio follows slider '+w);
          check(visible(a.speaker.querySelector('.stream-level'))===(w<246),'feedback '+w);
          key();
          check(document.activeElement===a.volBtn && visible(a.chip),'return '+w);
        }
        report.push([w,visible(a.stopLabel) ? a.stopLabel.textContent : '×']);
      }
      size(a,188);
      a.more.click();
      check(moreItems.map(x=>x.key).join()==='stats,pop,theater','More order');
      moreItems[0].run();
      check(visible(a.chip) && visible(a.chip.querySelector('.touch-chart')) && visible(a.more) && a.statsBox.textContent.includes('advertised') && box(a.statsBox).right <= box(a.chip).left + .5,'folded Stats');
      key();
      check(document.activeElement===a.more,'return to More');
      a.chip.click();
      a.stats={codec:'H264',height:1440,width:2560,fps:0,hw:false};
      m.paintChip(a);m.paintViewStats(a);size(a,188);
      check(document.activeElement===a.statsBox && a.statsBox.textContent.includes('0 fps'),'first sample');
      key();
      check(document.activeElement===a.chip && a.reading.textContent.includes('0 fps'),'quality after Escape');
      a.stats.fps=144; m.paintChip(a);
      let step=0;
      const seen = new Set();
      for (let w=188; w<=328; w++) {
        size(a,w);
        const next=['1440p','1440p144','H264 · 1440p144'].indexOf(a.reading.textContent);
        check(next>=step && box(a.chip).left >= box(a.whoGlass).right+7.5,'name and quality '+w+' '+JSON.stringify([a.reading.textContent,box(a.chip),box(a.whoGlass),getComputedStyle(a.whoGlass.parentElement).maxWidth]));
        seen.add(next);
        step=next;
      }
      check(seen.size===3,'all quality steps '+[...seen]);
      a.figure.classList.add('native-playback');
      size(a,188);
      check(row(a).length===4 && !visible(a.more) && !visible(a.pop),'native four-action boundary');
      a.figure.classList.remove('native-playback');
      size(a,246); a.volBtn.click();
      const before=box(a.volSlider), level=a.volSlider.value;
      a.volSlider.dispatchEvent(new PointerEvent('pointerdown',{pointerId:45,isPrimary:true}));
      size(a,188);
      const held=box(a.volSlider);
      check(held.width===before.width && held.x===before.x && held.y===before.y && visible(a.volReadout),'range held');
      window.dispatchEvent(new PointerEvent('pointerup',{pointerId:45}));
      size(a,188);
      check(box(a.volSlider).width===100 && a.volSlider.value===level && document.activeElement===a.volSlider,'range refitted');
      key();
      return report;
    })()`);
    console.log('Single Focus',JSON.stringify(single));
    await b.evaluate(`(() => {
      const second = add(1);
      stage.classList.add('stream-duo');
      for (const w of [232,260,288,328,390,509,510,640]) {
        size(a,w); size(second,w);
        check(visible(a.volBtn) && !visible(second.volBtn) && visible(a.volBtn.querySelector('.duo-volume-icon')),'audible only '+w);
        for (const v of [a,second]) {
          check(visible(v.sound) && box(v.sound).height===44 && box(v.sound).right<=box(v.actions).left+.5,'switch clearance '+w);
          check(Math.abs(box(v.chip).top-box(v.picture).top-4)<.5,'top row '+w);
        }
        check(['Game audio on · Mute|Listen to game','Mute|Listen','|'].includes(a.switchLabel.textContent+'|'+second.switchLabel.textContent),'shared shortening '+w);
      }
      size(a,232);size(second,232);
      a.chip.click();second.chip.click();
      check(visible(a.statsBox) && visible(second.statsBox) && visible(a.chip.querySelector('.touch-chart')),'two Stats');
      a.statsBox.click();
      a.volBtn.click();
      check(!visible(a.statsBox) && visible(second.statsBox) && visible(a.volSlider),'one panel each');
      hear(second);
      check(!visible(a.volSlider) && !visible(a.volBtn) && visible(second.volBtn),'audio transfer');
      second.toggleStats(false);
      stage.classList.replace('stream-duo','solo-focus');
      a.figure.classList.add('primary-stream');
      size(a,390);size(second,126);
      check(visible(a.sound) && !visible(a.volBtn),'lead listens without a slider');
      check(row(second).length===1 && second.actions.nextSibling===second.sound && visible(second.sound) && !visible(second.chip) && !visible(second.whoGlass),'secondary');
      check(Math.abs(box(second.sound).left-box(second.stop).right-8)<.5,'secondary gap '+JSON.stringify([box(second.sound),box(second.stop),box(second.actions),box(second.picture)]));
      Object.assign(window,{second});
    })()`);
    await b.send('Emulation.setEmulatedMedia',{features:[{name:'forced-colors',value:'active'}]});
    await b.evaluate(`(() => {
      check(getComputedStyle(second.sound).outlineStyle!=='none','forced-colour switch outline');
      hear(a);size(a,640);
      check(getComputedStyle(a.volSlider).appearance==='auto','native system range');
    })()`);
    await b.send('Emulation.setTouchEmulationEnabled',{enabled:false});
    await b.evaluate(`new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))`);
    await b.evaluate(`(() => {
      size(a,640);
      check(!a.picture.dataset.playback && !visible(a.more) && !visible(second.sound) && !visible(a.reading),'mouse restored');
    })()`);
    assert.deepEqual(b.pageErrors,[]);
    console.log('Equal and 3:1 playback controls passed');
  } finally { await b.close(); }
} finally { await host.close(); }
