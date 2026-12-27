// Run inside the desktop-sheet browser with synthetic presence and real player controls.
export async function testStreamReplacement() {
  const { RoomMedia, Peer } = await import('/room-media.mjs');
  const styles = [];
  for (const name of ['tokens','client','room-media','live']) {
    const link = document.createElement('link');
    link.rel='stylesheet'; link.href='/' + name + '.css'; styles.push(link);
    await new Promise(resolve => { link.onload=resolve; document.head.append(link); });
  }
  const tiles = document.createElement('div');
  let anchor = document.createElement('button');
  anchor.dataset.ctl = 'room:2:member:4:live';
  anchor.style.cssText = 'position:fixed;left:200px;top:2px';
  document.body.append(tiles, anchor);
  const members = new Map([[2,'Mara'],[3,'Max'],[4,'Ari']]);
  const video = id => ({kind:'video',track:id,member_id:id,codec:'av1',generation:50+id});
  const mara = video(2), max = video(3), ari = {...video(4),format:{height:2160}};
  const low = {...video(4),track:8,rendition_of:4,format:{height:720}};
  const rooms = new Map([[2,{name:'Lounge',tracks:[max,ari],members}],[3,{name:'Games',tracks:[mara],members}]]);
  let decode, peak=0, failRetry=false;
  const starts=[], pending=[], old=Peer.prototype.start;
  Peer.prototype.start = async function(entries,connected) {
    const id=entries[0].map.track;
    starts.push(id);
    if(id===4) pending.push({peer:this,connected});
    else if(id===2 && failRetry) throw Error('unavailable');
    else connected();
  };
  const media = Object.assign(Object.create(RoomMedia.prototype),{
    life:new AbortController(),rooms,memberId:1,watching:new Map(),nextLegSeq:0,tiles,stage:tiles,
    notice:document.createElement('span'),store:{},nativePlayback:false,selectedRoom:2,
    openRoom(id){this.selectedRoom=id},clearEnded(){},redraw(){peak=Math.max(peak,this.watching.size)},
    bindFocusTile(){},fitStreams(){},drawStage(){},dismissJoin(){},schedulePlaybackFit(){},
    memberBadge:()=>document.createElement('span'),discard(){},paintSpeaker(){},
    decodeState:async track => track===ari ? decode?.() : null,report:e=>{throw e}
  });
  const check=(ok,message)=>{if(!ok) throw Error(message)};
  const tick=()=>new Promise(resolve=>setTimeout(resolve,0));
  const panel=()=>document.querySelector('.stream-replacement');
  const choose=()=>media.chooseReplacement(2,ari,anchor);
  const button=text=>[...panel().querySelectorAll('button')].find(b=>b.textContent===text);
  const click=async text=>{button(text).click();await tick()};
  const watch=id=>[...media.watching.values()].find(v=>v.track.track===id);
  const feedback=()=>document.querySelector('.stream-toast[data-kind=replacement]')?.textContent;
  try {
    await media.watch(3,mara); await media.watch(2,max);
    const other=watch(3);
    choose();
    check(document.activeElement===button('Cancel') && button('Replace Mara').offsetHeight>=44,'chooser focus or hit height');
    document.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape'}));
    check(!panel() && document.activeElement===anchor,'Escape focus');
    choose();choose();check(!panel(),'second tap');
    choose();document.body.dispatchEvent(new PointerEvent('pointerdown',{bubbles:true}));
    check(!panel(),'outside dismissal');
    // W200: any Watch at the limit asks, wherever its button is.
    check(await media.startWatching(2,ari,null,anchor)===false && panel() && media.watching.size===2,'third stream did not ask');
    await click('Cancel');
    check(!media.watchAction({channel:2,members,tracks:[ari]},ari).querySelector('button').disabled,'Watch disabled at the limit');
    const hidden=document.createElement('button');
    anchor.focus();await media.startWatching(2,ari,null,hidden);
    check(panel() && anchor.getAttribute('aria-expanded')==='true','no shown anchor');
    await click('Cancel');
    members.set(4,'LongName'.repeat(6));
    choose();
    check(panel().scrollWidth===panel().clientWidth && panel().getBoundingClientRect().right<=innerWidth,'long name overflow');
    await click('Cancel');members.set(4,'Ari');
    let resolveProbe;
    decode=()=>new Promise(resolve=>{resolveProbe=resolve});
    choose();await click('Replace Mara');await click('Cancel');resolveProbe(null);await tick();
    check(!panel() && watch(2),'dismissed probe started a watch');
    decode=null;
    choose();rooms.get(3).tracks=[{...mara,generation:100}];await click('Replace Mara');
    check(button('Dismiss') && watch(2),'stale watched generation');
    await click('Dismiss');rooms.get(3).tracks=[mara];
    decode=()=> 'unsupported';choose();await click('Replace Mara');
    check(panel().textContent.includes('No AV1 decoder') && watch(2),'known decoder mismatch');
    await click('Dismiss');
    decode=()=> 'heavy';choose();await click('Replace Mara');
    const fixed=()=>[button('Watch in 4K'),button('Cancel')].map(b=>b.getBoundingClientRect().top).join();
    const before=fixed();
    rooms.get(2).tracks.push(low);
    const updated=anchor.cloneNode();
    media.replacementChooser.refresh();
    anchor.replaceWith(updated);anchor=updated;await tick();
    check(anchor.getAttribute('aria-expanded')==='true','lost sidebar anchor');
    check(button('Watch at 720p') && before===fixed() && document.activeElement===button('Cancel'),'late quality moved actions');
    rooms.get(2).tracks.pop();await click('Watch at 720p');
    check(!button('Watch at 720p') && before===fixed() && document.activeElement===button('Cancel') && watch(2),'expired quality');
    rooms.get(2).tracks.pop();await click('Watch in 4K');
    check(button('Dismiss') && watch(2),'expired 4K');
    await click('Dismiss');rooms.get(2).tracks.push(ari);
    choose();await click('Replace Mara');await click('Watch in 4K');
    const cancel=watch(4).figure.querySelector('.switch-cancel');
    cancel.focus();cancel.click();
    pending[0].connected();pending[0].peer.fail(Error('late'));await tick();
    check(media.watching.size===1 && document.activeElement===other.figure && feedback().includes('Max'),'cancel or late completion');
    await media.watch(3,mara);
    let probes=0;decode=()=>++probes===1 ? null : 'unsupported';
    choose();await click('Replace Mara');
    check(watch(2)?.connected && feedback().includes('No AV1 decoder') && feedback().includes('Mara again'),'late decoder recovery');
    decode=null;choose();await click('Replace Mara');
    anchor.focus();pending.at(-1).peer.fail(Error('connect'));await tick();
    check(watch(2)?.connected && document.activeElement===anchor && feedback().includes('Mara again'),'connection recovery stole focus');
    choose();await click('Replace Mara');rooms.get(3).tracks=[{...mara,generation:99}];
    pending.at(-1).peer.fail(Error('connect'));await tick();
    check(!watch(2) && feedback().includes('no longer available'),'restarted broadcast was recovered');
    rooms.get(3).tracks=[mara];await media.watch(3,mara);
    choose();await click('Replace Mara');failRetry=true;
    const beforeRetry=starts.length;
    pending.at(-1).peer.fail(Error('connect'));await tick();
    check(starts.length===beforeRetry+1 && !watch(2) && feedback().includes('reconnect'),'retry must stop after one failure');
    failRetry=false;await media.watch(3,mara);
    rooms.get(2).tracks.push(low);decode=()=> 'heavy';
    choose();await click('Replace Mara');
    check(!panel(),'an available rendition should start without another question');
    check(watch(4)?.publication.track===8 && starts.at(-1)===8,'wrong rendition');
    const light=watch(4);
    light.chip.click();
    const upgrade = light.statsBox.querySelector('button');
    check(upgrade?.textContent==='Watch in 4K','quality chip lost the 4K option');
    upgrade.focus(); media.paintViewStats(light);
    check(document.activeElement===upgrade,'statistics refresh stole upgrade focus');
    upgrade.click(); await tick();
    check(starts.at(-1)===4 && watch(3)===other,'upgrade changed the wrong picture');
    pending.at(-1).peer.fail(Error('connect')); await tick();
    check(watch(4)?.publication.track===8 && watch(4).connected,'failed upgrade did not recover the smooth version');
    return {peak,other:watch(3)===other,originalStarts:starts.filter(id=>id===3).length};
  } finally {
    media.life.abort(); media.replacementChooser?.close(false);
    for (const key of media.watching.keys()) await media.stopWatch(key);
    Peer.prototype.start=old;
    for(const node of [...styles,tiles,anchor]) node.remove();
    document.querySelector('.stream-toast[data-kind=replacement]')?.remove();
  }
}
