async function runNativeWatch(f) {
const finish=(cmd,payload)=>window.ipc.postMessage(JSON.stringify({cmd,payload}));
let stage='import';
try {
  const {RoomMedia}=await import('/client/room-media.mjs');
  stage='layout';
  document.body.replaceChildren();
  // Exercise layout in a hidden test window without exposing any desktop UI.
  Object.defineProperty(document,'hidden',{value:false});
  const tiles=document.createElement('div');
  document.body.append(tiles);
  const css=document.createElement('link');
  css.rel='stylesheet';css.href='/client/room-media.css';
  await new Promise((ok,fail)=>{css.onload=ok;css.onerror=fail;document.head.append(css)});
  const track={track:21,generation:f.generation,kind:'video',codec:'h264',member_id:1};
  const media=Object.assign(Object.create(RoomMedia.prototype),{
    life:new AbortController(),rooms:new Map([[f.channel,{name:'Fixture',members:new Map(),tracks:[track]}]]),
    memberId:2,watching:new Map(),nextLegSeq:0,tiles,notice:document.createElement('span'),
    getNativeCredentials:()=>f.login,store:{},clearEnded(){},redraw(){},bindFocusTile(){},fitStreams(){},
    memberBadge:()=>document.createElement('span'),discard(){},paintSpeaker(){},
    decodeState:async()=>{finish('error');return 'unsupported'},report:()=>finish('error')
  });
  stage='watch';
  const result=media.watch(f.channel,track);
  const v=[...media.watching.values()][0];
  v.figure.style.cssText='position:fixed;inset:0';
  v.video.parentElement.style.cssText='position:relative;width:540px;height:340px';
  v.video.style.cssText='width:100%;height:100%';
  stage='ready';
  if(!await result || !v.native || v.peer || v.stats.width!==256) throw Error();
  await new Promise(ok=>setTimeout(ok,1700));
  stage='fps';
  if(!v.stats.fps || !v.stats.mbps) throw Error();
  await media.stopWatch(v.key);
  finish('done');
}catch(e){finish('error',{stage,detail:String(e).slice(0,200)})}
}
