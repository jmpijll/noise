// W39–W48 · Synthetic W08 headers. Icon paths match the main client sprite.
(()=>{
const icons={"hash":"<line x1=\"4\" x2=\"20\" y1=\"9\" y2=\"9\"/><line x1=\"4\" x2=\"20\" y1=\"15\" y2=\"15\"/><line x1=\"10\" x2=\"8\" y1=\"3\" y2=\"21\"/><line x1=\"16\" x2=\"14\" y1=\"3\" y2=\"21\"/>","search":"<circle cx=\"11\" cy=\"11\" r=\"8\"/><path d=\"m21 21-4.3-4.3\"/>","pin":"<path d=\"M12 17v5\"/><path d=\"M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z\"/>","users":"<path d=\"M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2\"/><circle cx=\"9\" cy=\"7\" r=\"4\"/><path d=\"M22 21v-2a4 4 0 0 0-3-3.87\"/><path d=\"M16 3.13a4 4 0 0 1 0 7.75\"/>","plus":"<path d=\"M5 12h14\"/><path d=\"M12 5v14\"/>","down":"<path d=\"m6 9 6 6 6-6\"/>","more":"<circle cx=\"12\" cy=\"12\" r=\"1\"/><circle cx=\"19\" cy=\"12\" r=\"1\"/><circle cx=\"5\" cy=\"12\" r=\"1\"/>","bell":"<path d=\"M10.268 21a2 2 0 0 0 3.464 0\"/><path d=\"M3.262 15.326A1 1 0 0 0 4 17h16a1 1 0 0 0 .74-1.673C19.41 13.956 18 12.499 18 8A6 6 0 0 0 6 8c0 4.499-1.411 5.956-2.738 7.326\"/>","thread":"<path d=\"M14 9a2 2 0 0 1-2 2H6l-4 4V4a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2z\"/><path d=\"M18 9h2a2 2 0 0 1 2 2v11l-4-4h-6a2 2 0 0 1-2-2v-1\"/>","adduser":"<path d=\"M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2\"/><circle cx=\"9\" cy=\"7\" r=\"4\"/><line x1=\"19\" x2=\"19\" y1=\"8\" y2=\"14\"/><line x1=\"22\" x2=\"16\" y1=\"11\" y2=\"11\"/>"};
const svg=key=>'<svg aria-hidden="true" viewBox="0 0 24 24">'+icons[key]+'</svg>';
const actionNames={server:'Server menu',invite:'Invite people',thread:'Threads',pin:'Pinned messages',bell:'Notification settings',users:'Members',search:'Search messages',more:'More channel actions'};
const byId=id=>document.getElementById(id);
const scenes={
  query997:[232,360,340,true],
  side215:[215,663,297,true],side216:[216,663,296,true],side231:[231,663,281,true],
  sideMin:[200,663,312,true],sideMax:[380,663,248,true],sideWeb:[200,663,312,false],
  compact:[232,385,0,true],small:[264,360,411,false],below:[264,519,252,false],
  boundary:[264,520,251,false],win520:[264,520,251,true],
  middle:[264,540,231,false],last:[264,559,212,false],both:[264,560,211,false],over:[264,561,210,false],
  larger:[264,600,248,false],target651:[264,651,248,false],target652:[264,652,248,false],
  edge649:[264,649,248,false],edge650:[264,650,248,false],peek:[264,700,248,false],
  text95:[264,744,248,false],text96:[264,745,248,false],text97:[264,746,248,false],
  preview:[264,785,248,false],winFree785:[264,785,0,true],complete:[264,930,248,false],
  winSmall:[264,360,411,true],winTopic:[264,745,248,true],winEdge:[264,780,248,true],winFit:[264,781,248,true],
  winLong:[264,785,248,true],winWide:[264,930,248,true],
  winFree520:[377,520,0,true],winFree560:[337,560,0,true],regular:[264,663,248,true],wide:[264,863,248,false]
};
const root=byId('header-touch');
const frames=[...root.querySelectorAll('.ht-frame')];
const morePanel=document.createElement('div');
morePanel.popover='auto';
morePanel.id='header-extra';
morePanel.setAttribute('role','group');
morePanel.setAttribute('aria-label','More channel actions');
morePanel.className='ht-extra';
morePanel.innerHTML=['thread','pin','bell'].map(key=>'<button type="button" data-key="'+key+'">'+actionNames[key]+'</button>').join('');
root.append(morePanel);
let opener;
morePanel.addEventListener('beforetoggle',e=>{
  if(e.newState==='closed')opener?.setAttribute('aria-expanded','false');
});
// W42 · Share the disclosure across the matching frames. Leave empty space draggable.
const details=document.createElement('div');
details.id='header-details';
details.className='ht-details';
details.popover='auto';
details.setAttribute('role','group');
details.setAttribute('aria-label','Channel topic');
details.innerHTML='<strong></strong><p></p>';
root.append(details);
let anchor;
function positionDetails(){
  if(!details.matches(':popover-open'))return;
  const r=anchor.getBoundingClientRect(),bar=anchor.closest('.ht-bar').getBoundingClientRect();
  const x=Math.max(8,Math.min(r.left,innerWidth-details.offsetWidth-8));
  const below=bar.bottom+6,above=bar.top-details.offsetHeight-6;
  details.style.left=x+'px';
  details.style.top=Math.max(8,below+details.offsetHeight<=innerHeight-8?below:above)+'px';
}
details.addEventListener('beforetoggle',e=>{
  if(e.newState==='closed')anchor?.setAttribute('aria-expanded','false');
});
function dismissDetails(){
  if(details.matches(':popover-open'))details.hidePopover();
}
document.addEventListener('focusin',e=>{
  if(e.target!==anchor&&!details.contains(e.target))dismissDetails();
});
window.addEventListener('resize',positionDetails);
window.addEventListener('scroll',dismissDetails);
root.querySelectorAll('.ht-scroll').forEach(box=>box.addEventListener('scroll',dismissDetails));
function addTopicButton(frame,summary,access,title,topic,show){
  const name=frame.querySelector('.ht-name'),hash=name.previousElementSibling;
  const button=document.createElement('button');
  button.type='button';
  button.className='ht-read';
  button.dataset.key='topic';
  button.setAttribute('aria-expanded','false');
  button.setAttribute('aria-controls',details.id);
  button.setAttribute('aria-label',access==='B'?'Channel topic for '+title:title+', channel topic');
  button.setAttribute('aria-description',topic);
  button.title='Read channel topic';
  summary.setAttribute('aria-hidden','true');
  name.removeAttribute('title');
  if(access==='B'){
    button.classList.add('ht-info');
    button.innerHTML='<svg aria-hidden="true" viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M12 11v5m0-9v.4"/></svg>';
    name.after(button);
  }else{
    const heading=document.createElement('div');
    heading.className='ht-heading';
    heading.setAttribute('role','heading');
    heading.setAttribute('aria-level','1');
    hash.before(heading);
    heading.append(button);
    button.append(hash,name);
    if(show)button.append(summary);
    else if(access==='A')button.insertAdjacentHTML('beforeend',svg('down'));
  }
  button.popoverTargetElement=details;
  button.addEventListener('click',e=>{
    e.preventDefault();
    if(anchor===button&&details.matches(':popover-open'))return dismissDetails();
    dismissDetails();
    anchor=button;
    button.focus({preventScroll:true});
    details.firstChild.textContent='# '+title;
    details.lastChild.textContent=topic;
    details.showPopover({source:button});
    button.setAttribute('aria-expanded','true');
    positionDetails();
  });
}
// W44 · Full button boxes keep the Windows drag region outside the targets.
// W45 · Show the complete name and keep permission independent of shortcut visibility.
const menu=document.createElement('div');
menu.id='header-server-menu';
menu.className='ht-extra ht-server-menu';
menu.popover='auto';
menu.setAttribute('role','group');
menu.setAttribute('aria-labelledby','ht-full-name');
menu.innerHTML='<strong id="ht-full-name"></strong><button type="button" data-key="invite">Invite people</button><button type="button" data-key="close">Close</button>';
root.append(menu);
let menuButton;
menu.addEventListener('beforetoggle',e=>{
  if(e.newState==='closed')menuButton?.setAttribute('aria-expanded','false');
});
function openServer(button){
  if(menu.matches(':popover-open')&&button===menuButton){menu.hidePopover();return}
  menuButton=button;
  menu.firstChild.textContent=button.querySelector('.ht-server-name').textContent;
  menu.querySelector('[data-key="invite"]').hidden=!byId('header-invite').checked;
  const r=button.getBoundingClientRect();
  menu.showPopover({source:button});
  menu.style.left=Math.max(8,Math.min(innerWidth-menu.offsetWidth-8,r.left))+'px';
  menu.style.top=Math.max(8,r.bottom+4+menu.offsetHeight<=innerHeight-8?r.bottom+4:r.top-menu.offsetHeight-4)+'px';
  button.setAttribute('aria-expanded','true');
  menu.querySelector('button:not([hidden])').focus({preventScroll:true});
}
// W48 · A synthetic image stands in for an uploaded server icon.
function sampleMark(){
  const art=byId('header-initials').checked
    ? '<rect width="40" height="40" fill="#60497a"/><text x="20" y="27" text-anchor="middle" fill="white" font-family="Arial,sans-serif" font-weight="bold" font-size="19">AH</text>'
    : '<rect width="40" height="40" fill="#6458ad"/><circle cx="27" cy="14" r="8" fill="#ffcf83"/><path fill="#f58980" d="M0 26 12 13 40 36V40H0Z"/><path fill="#222556" d="m0 36 13-13 6 6 12-12 9 10v13H0Z"/>';
  return '<img alt="" src="data:image/svg+xml,'+encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40">'+art+'</svg>')+'">';
}
function showServer(frame,trial,drag,sidebar){
  const side=frame.querySelector('.ht-side .ht-bar');
  side.classList.add('ht-server-bar');
  const server=byId('header-server').checked?'After Hours Design Collective':'After Hours';
  const fit=trial==='B'?(frame.dataset.nameFit||byId('header-name-fit').value):'off';
  const mark=byId('header-mark').checked;
  const alignment=frame.dataset.markAlign;
  const image=mark&&alignment!=='off'?sampleMark():'';
  if(image)frame.querySelector('.ht-rail b:last-child').innerHTML=image;
  const icon=mark&&!(fit==='C'&&sidebar<232)?'<i aria-hidden="true">'+(image||'AH')+'</i>':'';
  const iconSpace=icon?(['B','C'].includes(alignment)?24:26):0;
  const invite=byId('header-invite').checked&&!(fit==='B'&&mark&&sidebar-94-iconSpace<96);
  frame.dataset.server=trial;
  side.innerHTML='<button type="button" class="ht-server" data-key="server"><span class="ht-server-face">'+icon+'<span class="ht-server-name">'+server+'</span>'+svg('down')+'</span></button>'+
    (invite?'<span class="ht-free" aria-hidden="true"></span><button type="button" class="ht-invite" data-key="invite" aria-label="Invite people"><span class="ht-server-face">'+svg('adduser')+'</span></button>':'');
  if(fit!=='off'||alignment!=='off'){
    const button=side.querySelector('.ht-server');
    button.setAttribute('aria-controls',menu.id);
    button.setAttribute('aria-expanded','false');
    button.setAttribute('aria-label',server+' · Server menu');
  }
  if(drag!=='off'){
    frame.dataset.drag=drag;
    frame.dataset.tint=byId('header-tint').checked;
    frame.querySelector('.ht-actions').insertAdjacentHTML('beforebegin','<span class="ht-free" aria-hidden="true"></span>');
  }
  const report=frame.parentElement.parentElement.querySelector('.ht-measure');
  if(report){
    const gap=side.querySelector('.ht-free')?.offsetWidth;
    const chat=frame.querySelector('.ht-chat .ht-free');
    report.textContent=(fit!=='off'?'Name space · '+(side.querySelector('.ht-server-face').offsetWidth-38-iconSpace)+' px. ':'')+(invite?'Gap between server controls · '+gap+' px. ':'')+
      (chat?'Before the chat tools · '+chat.offsetWidth+' px.':'');
  }
}
// W47 · Test the rendered text with the current binding, independent of the icon breakpoint.
function fitJumpHint(frame){
  const button=frame.querySelector('.ht-jump-button');
  const binding=byId('header-binding').value;
  const keys=binding.replace('Control','Ctrl').replaceAll('+',' ');
  const name=button.getAttribute('aria-label');
  const enabled=keys&&byId('header-hint').checked;
  if(binding)button.setAttribute('aria-keyshortcuts',binding);
  button.title=enabled?name+' ('+keys+')':name;
  if(!enabled)return;
  const rule=frame.dataset.choiceHint||byId('header-hint-fit').value;
  const label=button.querySelector('.ht-jump span');
  const chip=document.createElement('small');
  chip.setAttribute('aria-hidden','true');
  chip.textContent=keys;
  label.after(chip);
  if(rule==='A')return;
  const full=label.textContent;
  const fits=()=>{
    const available=label.getBoundingClientRect().width;
    label.style.flex='none';
    const needed=label.getBoundingClientRect().width;
    label.style.removeProperty('flex');
    return needed<=available;
  };
  if(fits())return;
  if(rule==='C'){
    label.textContent='Jump to…';
    if(fits())return;
    label.textContent=full;
  }
  chip.remove();
}
// W46 · Compare the tap area with the first row underneath, even when scrolled.
function showJump(frame,scene){
  const trial=frame.dataset.choiceJump||byId('header-jump').value;
  delete frame.dataset.jump;
  if(trial==='off')return;
  frame.dataset.jump=byId('header-touch-mode').checked?trial:'A';
  const rows=['general','design','feedback'].map(name=>'<button type="button" data-key="'+name+'">'+svg('hash')+name+'</button>');
  frame.querySelector('.ht-jump').outerHTML='<div class="ht-jump-row"><button type="button" data-key="jump" class="ht-jump-button" aria-label="Search or jump to a channel, person or action">'+
    '<span class="ht-jump">'+svg('search')+'<span>Search or jump to…</span></span></button></div>'+
    '<div class="ht-list">'+rows.join('')+'</div>';
  fitJumpHint(frame);
  if(byId('header-scrolled').checked)frame.querySelector('.ht-list').scrollTop=16;
  if(scene==='query997'){
    frame.querySelector('.ht-members').innerHTML='<div class="ht-bar">Results <small>12</small></div><div class="ht-query">'+svg('search')+'weekly review</div>';
    frame.querySelector('.ht-msg').textContent='Viewing message context';
  }
}
function draw(){
  if(menu.matches(':popover-open'))menu.hidePopover();
  dismissDetails();
  if(morePanel.matches(':popover-open'))morePanel.hidePopover();
  const title=byId('header-long').checked?'product-design-feedback':'general';
  const topic=byId('header-copy').value;
  for(const frame of frames){
    const scene=frame.dataset.scene||byId('header-size').value;
    const compact=scene==='compact'||scene==='query997';
    const [sidebar,space,roster,win]=scenes[scene];
    const trial=frame.dataset.choice||byId('header-trial').value;
    frame.dataset.trial=byId('header-touch-mode').checked?trial:'A';
    const expansion=frame.dataset.trial==='B'&&!compact?(frame.dataset.expansion||byId('header-expansion').value):'A';
    const rule=expansion==='B'?(frame.dataset.topic||byId('header-topic').value):'A';
    const fold=space<(expansion==='C'?560:520)||compact;
    const label=space>=(expansion==='B'?560:520);
    const keys=fold?['users','search','more']:['thread','pin','bell','users','search'];
    const action=key=>{
      const field=key==='search'&&label;
      const disclosure=key==='more'?' popovertarget="header-extra" aria-controls="header-extra" aria-expanded="false"':'';
      return '<button type="button" class="'+(field?'ht-frame-search':'')+'" data-key="'+key+'" title="'+actionNames[key]+'" aria-label="'+actionNames[key]+'"'+disclosure+'><span class="ht-face">'+svg(key)+(field?'Search':'')+'</span></button>';
    };
    frame.dataset.guides=byId('header-guides').checked;
    frame.dataset.fold=fold;
    frame.dataset.cap=win&&!roster;
    frame.style.setProperty('--search-width','clamp(var(--search-w-min),'+(space-(expansion==='A'?402:442))+'px,var(--search-w))');
    const focused=frame.contains(document.activeElement)?document.activeElement.dataset.key:null;
    frame.innerHTML='<div class="ht-rail" aria-hidden="true"><b>'+svg('thread')+'</b><b>AH</b></div>'+
      '<div class="ht-side" style="width:'+sidebar+'px"><div class="ht-bar">After Hours'+svg('down')+svg('adduser')+'</div><div class="ht-jump">'+svg('search')+'Search or jump to…</div></div>'+
      '<div class="ht-chat" style="width:'+space+'px"><div class="ht-bar">'+svg('hash')+'<span class="ht-name" title="'+title+'">'+title+'</span>'+
      (topic?'<span class="ht-topic"><span></span></span>':'')+
      '<div class="ht-actions" role="group" aria-label="Channel actions">'+keys.map(action).join('')+'</div></div>'+
      '<div class="ht-msg"><i>J</i><b>Jules</b><span>Can we try the new build tonight?</span></div></div>'+
      (roster?'<div class="ht-side ht-members" style="width:'+roster+'px"><div class="ht-bar">Members <small>24</small></div><div class="ht-online">Online — 12</div></div>':'<div class="ht-cap-space"></div>')+
      (win?'<div class="ht-caption" aria-label="Simulated Windows caption"><span>−</span><span>□</span><span>×</span></div>':'');
    const candidate=frame.dataset.choiceDrag||byId('header-drag').value;
    const drag=win&&frame.dataset.trial==='B'&&topic&&(frame.dataset.access||byId('header-access').value)==='C'?candidate:'off';
    delete frame.dataset.server;
    delete frame.dataset.drag;
    delete frame.dataset.tint;
    const summary=frame.querySelector('.ht-topic');
    if(summary){
      const access=frame.dataset.access||byId('header-access').value;
      const enabled=frame.dataset.trial==='B'&&access!=='off';
      const reserved=drag==='B'?36:enabled&&access==='B'?44:0; // 8 px already separate the title and tools.
      // Measure the text space left after the name, divider, padding and toolbar.
      // Keep the full topic readable by assistive technology even when it is hidden visually.
      summary.firstElementChild.textContent=topic;
      summary.title=topic;
      const available=summary.clientWidth-reserved-parseFloat(getComputedStyle(summary).paddingLeft);
      const fits=reserved?summary.firstElementChild.offsetWidth<=available:summary.scrollWidth<=summary.clientWidth;
      const show=rule==='A'?space>=650:label&&(fits||(rule==='B'&&available>=96));
      summary.classList.toggle('ht-offscreen',!show);
      if(enabled)addTopicButton(frame,summary,access,title,topic,show);
    }
    const serverTrial=frame.dataset.choiceServer||byId('header-server-trial').value;
    const touch=byId('header-touch-mode').checked;
    frame.dataset.markAlign=frame.dataset.choiceMark||byId('header-mark-align').value;
    frame.dataset.axes=byId('header-axes').checked;
    if(touch||frame.dataset.markAlign!=='off')showServer(frame,!touch||drag==='C'?'A':serverTrial,drag,sidebar);
    else if(byId('header-measure'))byId('header-measure').textContent='';
    showJump(frame,scene);
    if(focused)(frame.querySelector('[data-key="'+focused+'"]')||(focused==='invite'&&frame.querySelector('.ht-server'))||frame.querySelector('[data-key="more"]')||frame.querySelector('[data-key="thread"]')).focus({preventScroll:true});
  }
}
// Keep the interactive part of a desktop sample in view inside narrow library pages.
function revealActions(){
  const viewport=frames[0].parentElement,actions=frames[0].querySelector('.ht-actions');
  const end=actions.getBoundingClientRect().right-viewport.getBoundingClientRect().left+viewport.scrollLeft;
  viewport.scrollLeft=Math.max(0,end+16-viewport.clientWidth);
}
for(const input of root.querySelectorAll('select,input'))input.addEventListener('change',()=>{
  if(input.id==='header-mark-align'&&input.value!=='off'){
    if(!byId('header-mark').checked){
      byId('header-mark').checked=true;
      byId('header-axes').checked=true;
      byId('header-guides').checked=false;
    }
    byId('header-name-fit').value='C';
    byId('header-server-trial').value='B';
    byId('header-drag').value='B';
    byId('header-jump').value='B';
    if(scenes[byId('header-size').value][0]<232&&byId('header-touch-mode').checked)byId('header-size').value='compact';
  }
  if(input.id==='header-hint-fit'){
    byId('header-jump').value='B';
    byId('header-hint').checked=true;
    if(!byId('header-binding').value)byId('header-binding').value='Control+K';
    byId('header-size').value='sideMin';
  }
  if(input.id==='header-jump'&&input.value!=='off'){
    byId('header-touch-mode').checked=true;
    byId('header-trial').value='B';
    byId('header-drag').value='B';
    byId('header-access').value='C';
    byId('header-server-trial').value='B';
    byId('header-name-fit').value='C';
  }
  if(input.id==='header-name-fit'&&input.value!=='off'){
    for(const id of ['header-touch-mode','header-mark','header-server','header-invite'])byId(id).checked=true;
    for(const id of ['header-trial','header-server-trial','header-drag'])byId(id).value='B';
    byId('header-access').value='C';
    byId('header-size').value='sideMin';
  }
  if(input.id==='header-server-trial'){
    byId('header-name-fit').value='off';
    byId('header-touch-mode').checked=true;
    byId('header-trial').value='B';
    byId('header-access').value='C';
    byId('header-drag').value='B';
  }
  if(input.id==='header-drag'&&input.value!=='off'){
    if(input.value==='C')byId('header-server-trial').value='A';
    byId('header-access').value='C';
    byId('header-topic').value='B';
    byId('header-trial').value='B';
    byId('header-expansion').value='B';
    byId('header-touch-mode').checked=true;
    if(!byId('header-copy').value)byId('header-copy').selectedIndex=0;
    if(!scenes[byId('header-size').value][3])byId('header-size').value='compact';
  }
  if(input.id==='header-access'&&input.value!=='off'){
    byId('header-topic').value='B';
    byId('header-trial').value='B';
    byId('header-expansion').value='B';
    byId('header-touch-mode').checked=true;
  }
  if(input.id==='header-topic'){
    byId('header-touch-mode').checked=true;
    byId('header-trial').value='B';
    byId('header-expansion').value='B';
    if(scenes[byId('header-size').value][1]<560)byId('header-size').value='preview';
  }
  if(input.id==='header-expansion'){
    byId('header-trial').value='B';
    byId('header-touch-mode').checked=true;
    const w=scenes[byId('header-size').value][1];
    if(w<520||w>=560)byId('header-size').value='boundary';
  }
  draw();
  const sidebarInput=['header-mark-align','header-axes','header-initials','header-jump','header-hint-fit','header-hint','header-binding','header-scrolled',
    'header-name-fit','header-server-trial','header-invite','header-mark','header-server','header-touch-mode'];
  if(sidebarInput.includes(input.id)||input.id==='header-size')frames[0].parentElement.scrollLeft=0;
  else revealActions();
});
new ResizeObserver(revealActions).observe(frames[0].parentElement);
root.addEventListener('click',e=>{
  const button=e.target.closest('button[data-key]');
  if(!button||button.dataset.key==='topic')return;
  if(button.dataset.key==='server'&&button.hasAttribute('aria-controls'))openServer(button);
  if(menu.contains(button)){
    menu.hidePopover();
    menuButton.focus({preventScroll:true});
    if(button.dataset.key==='close')return;
  }
  if(button.dataset.key==='more'){
    opener=button;
    const r=button.getBoundingClientRect();
    morePanel.style.left=Math.max(8,Math.min(innerWidth-238,r.right-230))+'px';
    morePanel.style.top=(r.bottom+162<innerHeight?r.bottom+4:Math.max(8,r.top-154))+'px';
    return;
  }
  const key=button.dataset.key;
  root.querySelector('output').textContent='Sample action · '+(key==='jump'?'Open the command palette':actionNames[key]||'#'+key);
  if(morePanel.contains(button)){
    morePanel.hidePopover();
    opener.focus({preventScroll:true});
  }
});
morePanel.addEventListener('toggle',e=>{
  if(e.newState==='open'&&morePanel.matches(':popover-open')){
    opener.setAttribute('aria-expanded','true');
    morePanel.querySelector('button').focus({preventScroll:true});
  }
});
draw();
document.fonts.ready.then(draw);
})();
