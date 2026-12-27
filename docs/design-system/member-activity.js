// W56 and W58. All names and activity are local examples. The count excludes stream-only publishers.
const activityPeople = [
  ['Jules',1], ['Mara',2,'live','micoff'], ['Jamie',3,'listener','head'],
  ['Maximilian Hart',4,'live','moderator'], ['Noor',1,'moderator','moderator'],
  ['Ari',2,'live'], ['Riley Bennett',3,'sharing','monitor'], ['Theo',4], ['Ivy',1]
];
const activityIcon = (id,size='xs') => '<svg class="i '+size+'" aria-hidden="true"><use href="#i-'+id+'"/></svg>';
const activityAvatar = ([name,index]) => '<span class="avatar" aria-hidden="true" style="background:var(--avatar-'+index+')">'+name[0]+'</span>';

function activityPane(pane, trial, width, room, caption, guide, mute='off') {
  pane.toggleAttribute('data-mutes',mute!=='off');
  pane.style.width=width+'px';
  pane.toggleAttribute('data-guide',guide);
  const title=caption && width<240 ? '<span aria-label="Members">'+activityIcon('users','s')+'</span>' : 'Members <small>9</small>';
  pane.innerHTML='<div class="ma-title">'+title+(caption?'<span class="ma-cap" aria-hidden="true"><span>−</span><span>□</span><span>×</span></span>':'')+'</div>';
  const inVoice=activityPeople.slice(0,6), riley=activityPeople[6], online=activityPeople.slice(7);
  const group=(title,people,count=people.length)=>{
    const section=document.createElement('section');
    section.className='member-group';
    const heading=document.createElement('h3');
    heading.dataset.count=count;
    heading.innerHTML='<span>'+title+'</span>';
    heading.title=title+' — '+count;
    section.append(heading);
    for(const person of people){
      const [name,,kind,mark]=person;
      const sharing=kind==='sharing'&&trial!=='base', live=kind==='live'||sharing;
      const muted=mute!=='off'&&kind==='live'&&(mark==='micoff'||mark==='moderator');
      const status=mark==='moderator'?'Muted by a moderator':'Muted';
      const text=muted&&mute==='C'?'Streaming · muted':live?'Streaming in '+room:kind==='listener'?'In voice · listening':
        kind==='moderator'?'In voice · muted':inVoice.includes(person)?'In voice':'';
      const detail=muted?'Streaming in '+room+(mute==='base'?'':' · '+status):sharing?text+' without joining the call':text||'Online';
      let icon=sharing?activityIcon('monitor'):'';
      if(muted&&mute==='B')icon=mark==='moderator'?
        '<span class="server-muted-mark" aria-hidden="true">'+activityIcon('micoff')+activityIcon('shield','sm-shield')+'</span>':activityIcon('micoff');
      const button=document.createElement('button');
      button.type='button';
      button.className='member';
      button.toggleAttribute('data-riley',person===riley);
      if(muted)button.dataset.mute=mark;
      const rowDetail=muted&&mute==='A'?text:detail;
      button.title=rowDetail;
      button.setAttribute('aria-label',name+', '+rowDetail);
      button.setAttribute('aria-haspopup','dialog');
      button.setAttribute('aria-expanded','false');
      button.innerHTML='<span class="member-avatar-wrap">'+activityAvatar(person)+'<span class="member-dot" aria-hidden="true"></span></span>'+
        (text?'<span class="member-activity'+(live?' is-live':'')+'">'+icon+'<span class="ma-line">'+(sharing||(muted&&mute==='B')?'Streaming · '+room:text)+'</span></span>':'')+
        '<span class="member-name">'+name+'</span>';
      button.onclick=()=>activityProfile(button,name,detail,live,room,muted&&mute!=='base'?status:'');
      section.append(button);
    }
    pane.append(section);
  };
  if(trial==='B')group(room,[...inVoice,riley],'6 in voice');
  else group('In '+room,inVoice);
  if(trial==='C')group('Streaming only',[riley]);
  if(trial==='A'||trial==='base')online.unshift(riley);
  group('Online',online);
}

// W59 · Let the full room name wrap and keep the mute in the profile description.
function sampleProfileMute(line,reason){
  const mute=document.createElement('span');
  mute.className='mp-muted';
  mute.textContent=reason;
  line.append('\n',mute);
}

function activityProfile(button,name,detail,live,room,reason){
  const card=document.createElement('div');
  card.className='ma-profile';
  card.popover='auto';
  card.setAttribute('role','dialog');
  card.setAttribute('aria-label',name);
  card.innerHTML='<strong>'+name+'</strong><p>'+(reason?'Streaming in '+room:detail)+'</p>'+
    (live?'<button class="btn btn-accent" type="button">Watch</button> ':'')+'<button type="button" class="btn">Close</button>';
  if(reason)sampleProfileMute(card.querySelector('p'),reason);
  card.querySelector('p').id='ma-profile-status';
  card.setAttribute('aria-describedby','ma-profile-status');
  card.lastElementChild.onclick=()=>card.hidePopover();
  if(live)card.querySelector('.btn-accent').onclick=()=>card.querySelector('p').textContent='Preview only · Watch '+name+'’s stream in '+room;
  card.onbeforetoggle=event=>{
    if(event.newState==='closed'){
      button.setAttribute('aria-expanded','false');
      if(card.contains(document.activeElement))button.focus({preventScroll:true});
      queueMicrotask(()=>card.remove());
    }
  };
  document.body.append(card);
  button.setAttribute('aria-expanded','true');
  card.showPopover();
  card.querySelector('button').focus({preventScroll:true});
}

function activitySidebar(side, room, guide, mute='off'){
  side.toggleAttribute('data-mutes',mute!=='off');
  side.toggleAttribute('data-guide',guide);
  side.innerHTML='<div class="ma-title">After Hours</div><div class="ma-jump"><svg class="i s" viewBox="0 0 24 24" aria-hidden="true"><circle cx="10" cy="10" r="7"/><path d="m15 15 6 6"/></svg>Search or jump to…</div>'+
    '<div class="ma-room">'+activityIcon('vol','s')+'<span>'+room+'</span><small>6</small></div>';
  for(const person of activityPeople.slice(0,7)){
    const [name,,kind,mark]=person;
    const glyph=mark==='moderator'?'<span class="server-muted-mark">'+activityIcon('micoff')+activityIcon('shield','sm-shield')+'</span>':mark?activityIcon(mark):'';
    const focus=mute!=='off'&&kind==='live'&&mark?' data-mute="'+mark+'"':kind==='sharing'?' data-riley':'';
    side.insertAdjacentHTML('beforeend','<div class="ma-person"'+focus+'>'+glyph+activityAvatar(person)+
      '<span class="ma-line">'+name+'</span>'+(['live','sharing'].includes(kind)?'<b>LIVE</b>':'')+'</div>');
  }
}

const activityExample=document.getElementById('member-streams');
if(activityExample){
  const el=id=>document.getElementById('member-'+id);
  function paint(event){
    if(event?.target===el('placement'))el('mute').value=el('placement').value==='C'?'A':'off';
    if(el('mute').value!=='off')el('placement').value='C';
    const room=el('long').checked?'Lounge for Friday design reviews':'Lounge';
    activitySidebar(activityExample.querySelector('.ma-side'),room,el('guide').checked,el('mute').value);
    activityPane(activityExample.querySelector('.ma-members'),el('placement').value,Number(el('width').value),
      room,el('cap').checked,el('guide').checked,el('mute').value);
  }
  activityExample.addEventListener('change',paint);
  paint();
}
