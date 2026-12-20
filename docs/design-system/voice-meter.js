// Synthetic V14 meter. The example never asks for audio or changes preferences.
function sensitivityExample(row) {
  const get = selector => row.querySelector(selector);
  const meter = get('.meter'), scale = get('.meter-l');
  const label = get('.ml-thr'), you = get('.ml-you');
  const low = get('.ml-min'), high = get('.ml-max');
  const note = document.createElement('span');
  note.className = 'threshold-note';
  note.setAttribute('aria-hidden','true');
  const db = value => String(value).replace('-', '−') + ' dB';
  const position = value => (value + 60) / 60;
  let choice='B', level=null, threshold=-40, manual=false, live='A';
  const reading = document.createElement('span');
  reading.className = 'input-reading';
  reading.setAttribute('aria-hidden','true');
  const digits = document.createElement('span');
  reading.append('Input',digits);
  // Match Settings.paintMeter for A. For B and C only the live reading uses this line.
  function arrange() {
    if (live!=='A') {
      low.style.visibility=high.style.visibility='';
      return;
    }
    const gap=8, width=scale.clientWidth;
    const items=[];
    if (choice==='A') items.push({el:label, at:position(threshold)});
    if (level!==null) items.push({el:you, at:position(level)});
    items.sort((a,b)=>a.at-b.at);
    const room=items.reduce((sum,c)=>sum+c.el.offsetWidth+gap,0);
    const ends=low.offsetWidth+high.offsetWidth+room+gap<=width;
    low.style.visibility=high.style.visibility=ends?'':'hidden';
    let edge=ends?low.offsetWidth+gap:0;
    const limit=ends?width-high.offsetWidth-gap:width;
    for(const c of items) {
      c.w=c.el.offsetWidth;
      c.x=Math.max(edge,Math.min(width*c.at-c.w/2,limit-c.w));
      edge=c.x+c.w+gap;
    }
    edge=limit;
    for(const c of items.reverse()) {
      c.x=Math.max(0,Math.min(c.x,edge-c.w));
      c.el.style.left=c.x.toFixed(1)+'px';
      edge=c.x-gap;
    }
  }
  function draw(variant=choice, signal=level, value=threshold, adjusted=manual, positionTrial=live) {
    choice=variant;
    live=choice==='B'?positionTrial:'A';
    row.dataset.livePosition=live;
    level=signal;
    manual=adjusted;
    threshold=Math.round(Math.max(-60,Math.min(0,value)));
    row.dataset.readout=choice;
    row.style.setProperty('--gate',position(threshold)*100+'%');
    meter.style.setProperty('--level',level===null?'0%':position(level)*100+'%');
    get('input[value='+(manual?'manual':'auto')+']').checked=true;
    meter.setAttribute('aria-valuenow',threshold);
    meter.setAttribute('aria-valuetext','Threshold '+db(threshold)+(manual?'':', automatic')+
      (level===null?'':', your level '+db(level)+', '+(level>=threshold?'above':'below')+' the threshold'));
    label.textContent='threshold '+db(threshold);
    label.hidden=choice!=='A';
    note.textContent=choice==='B'?db(threshold):label.textContent;
    if(choice==='B') meter.append(note);
    else if(choice==='C') get('#sr-sens').after(note);
    else note.remove();
    you.hidden=level===null || live!=='A';
    if(!you.hidden) you.textContent='you '+db(level);
    if(live==='A') reading.remove();
    else {
      reading.dataset.state=level===null?'idle':level>=threshold?'above':'below';
      digits.textContent=level===null?'—':db(level);
      if(live==='B') scale.append(reading);
      else get('#sr-sens').after(reading);
    }
    arrange();
  }
  get('.seg2').onchange=e=>draw(choice,level,e.target.value==='auto'?-40:threshold,e.target.value==='manual');
  meter.onkeydown=e=>{
    if(e.altKey||e.ctrlKey||e.metaKey)return;
    const next={ArrowLeft:threshold-1,ArrowDown:threshold-1,ArrowRight:threshold+1,
      ArrowUp:threshold+1,Home:-60,End:0,PageDown:threshold-5,PageUp:threshold+5}[e.key];
    if(next===undefined)return;
    e.preventDefault();
    draw(choice,level,next,true);
  };
  const drag=e=>{
    const rect=meter.getBoundingClientRect();
    draw(choice,level,(e.clientX-rect.x)/rect.width*60-60,true);
  };
  meter.onpointerdown=e=>{
    if(e.button!==0)return;
    meter.setPointerCapture(e.pointerId);
    meter.focus({preventScroll:true});
    drag(e);
  };
  meter.onpointermove=e=>{if(meter.hasPointerCapture(e.pointerId))drag(e);};
  new ResizeObserver(arrange).observe(scale);
  return {draw};
}
