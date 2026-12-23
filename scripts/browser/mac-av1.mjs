// Synthetic 640x360 AV1 Main keyframes. Regenerate each with:
// ffmpeg -f lavfi -i color=c=red:size=640x360:rate=30 -frames:v 1 -c:v libaom-av1
//   -usage realtime -cpu-used 8 -pix_fmt yuv420p -f obu - | base64
import { Peer, RoomMedia, preferredCodecs } from './room-media.mjs';

const frames = [
  'EgAKCwAAAAzE/2c2vkAQMlQQAIWgBBBBCAAAtFVVzrFJVQ2Rtz2h2sFHtW1p6Pi/Vd1g8swxmD5tNVR+95Qr2ZjLPlpTOemfg9xjmQfcZS4WijSwQ7Nz+rfQNEzUD0wdG0I05yM=',
  'EgAKCwAAAAzE/2c2vkAQMlQQAIWgBBBBCAAAtFVVOEHh5+i8k9m4bAUMgZp/b2EajRCiUSJUra5Qz5iQVXQr2ZjLPlpTOemfg9xjmQfcZS4WijSwQ7Nz+rfQNEzUD0wdG0I05yM=',
];

async function decode(hardwareAcceleration) {
  const config = {codec:'av01.0.01M.08',codedWidth:640,codedHeight:360,hardwareAcceleration};
  const pixels = [];
  let decoder, error;
  try {
    if (!globalThis.VideoDecoder || !(await VideoDecoder.isConfigSupported(config)).supported)
      return {hardwareAcceleration,supported:false};
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    const ctx = canvas.getContext('2d');
    decoder = new VideoDecoder({
      output(frame) {
        try {
          if (frame.displayWidth !== 640 || frame.displayHeight !== 360) throw Error('Unexpected size');
          ctx.drawImage(frame,0,0,1,1);
          pixels.push([...ctx.getImageData(0,0,1,1).data]);
        } catch (e) { error = e.message; }
        finally { frame.close(); }
      },
      error(e) { error = e.message; },
    });
    decoder.configure(config);
    frames.forEach((base64,i) => decoder.decode(new EncodedVideoChunk({
      type:'key',timestamp:i*33333,data:Uint8Array.from(atob(base64),c=>c.charCodeAt(0)),
    })));
    await decoder.flush();
  } catch (e) { error ??= e.message; }
  finally { if (decoder && decoder.state !== 'closed') decoder.close(); }
  const ok = !error && pixels.length === 2 && pixels[0][0] > 180 && pixels[0][2] < 60 &&
    pixels[1][0] < 60 && pixels[1][2] > 180;
  return {hardwareAcceleration,pixels,error,ok};
}

// WebKit can suspend a hidden video element while its RTP track keeps
// decoding. Read that received track directly in a dedicated worker.
function processTrack() {
  self.onmessage = async ({data:track}) => {
    try {
      const reader = new MediaStreamTrackProcessor({track}).readable.getReader();
      while (true) {
        const {value:frame,done} = await reader.read();
        if (done) return;
        try { self.postMessage({frame},[frame]); }
        finally { frame.close(); }
      }
    } catch (e) { self.postMessage({error:e.message}); }
  };
}

// Optional real RTP smoke test. Only the publisher is synthetic. The receiving
// Peer uses the same watch offer and track handling as a live room.
async function localRtp(codecName) {
  const allowed = preferredCodecs('video',codecName,true);
  if (!allowed.length) return {ok:false,error:'WebKit has no ' + codecName + ' RTP sender'};
  const source = document.createElement('canvas');
  source.width = 640;
  source.height = 360;
  const paint = source.getContext('2d');
  const read = document.createElement('canvas').getContext('2d');
  const video = document.createElement('video');
  video.muted = video.playsInline = true;
  document.body.append(video);
  const publisher = new RTCPeerConnection({iceServers:[],bundlePolicy:'max-bundle'});
  const pause = () => new Promise(resolve=>setTimeout(resolve,75));
  const deadline = performance.now() + 15000;
  let track, timer, error, count = 0, worker, workerURL, copy;
  const receiver = new Peer({host:async (_,offer)=>{
    await publisher.setRemoteDescription({type:'offer',sdp:offer.sdp});
    const tx = publisher.getTransceivers()[0];
    tx.direction = 'sendonly';
    tx.setCodecPreferences(allowed);
    await tx.sender.replaceTrack(track);
    await publisher.setLocalDescription(await publisher.createAnswer());
    while (publisher.iceGatheringState !== 'complete' && performance.now() < deadline) await pause();
    const {sdp} = publisher.localDescription;
    const rtpmap = new RegExp('^a=rtpmap:\\d+ ' + codecName + '/90000\\s*$', 'im');
    if (!rtpmap.test(sdp)) throw Error(codecName + ' missing from answer');
    return {sdp};
  }},1,e=>{ error = e.message; });
  const diagnostics = {hidden:document.hidden,video:[],track:[]};
  const colors = new Set();
  const sample = (image,path) => {
    const width = image.displayWidth ?? image.videoWidth;
    const height = image.displayHeight ?? image.videoHeight;
    if (!width || !height) return;
    read.clearRect(0,0,1,1);
    read.drawImage(image,Math.floor(width/2),Math.floor(height/2),1,1,0,0,1,1);
    const pixel = [...read.getImageData(0,0,1,1).data];
    const [r,,b] = pixel;
    if (diagnostics[path].length < 8) diagnostics[path].push(pixel);
    if (r > 180 && b < 60) colors.add('red');
    if (b > 180 && r < 60) colors.add('blue');
  };
  try {
    paint.fillStyle = 'red';
    paint.fillRect(0,0,640,360);
    [track] = source.captureStream(12).getVideoTracks();
    timer = setInterval(()=>{
      paint.fillStyle = count++ % 8 < 4 ? 'red' : 'blue';
      paint.fillRect(0,0,640,360);
      track.requestFrame?.();
    },85);
    await receiver.start([{map:{kind:'video',direction:'watch',codec:codecName,track:1},receive(remote) {
      video.srcObject = new MediaStream([remote]);
      video.play().catch(e=>{ diagnostics.playError = e.message; });
      try {
        workerURL = URL.createObjectURL(new Blob(['('+processTrack.toString()+')()'],{type:'text/javascript'}));
        worker = new Worker(workerURL);
        worker.onerror = e=>{ diagnostics.workerError = e.message; };
        worker.onmessage = ({data:{frame,error}}) => {
          if (error) { diagnostics.workerError = error; return; }
          try { sample(frame,'track'); }
          catch (e) { diagnostics.workerError = e.message; }
          finally { frame.close(); }
        };
        copy = remote.clone();
        try { worker.postMessage(copy); }
        catch { worker.postMessage(copy,[copy]); }
      } catch (e) { diagnostics.workerError = e.message; }
    }}]);
    while (!error && performance.now() < deadline && colors.size !== 2) {
      await pause();
      if (video.readyState < 2) continue;
      try { sample(video,'video'); }
      catch (e) { diagnostics.videoError = e.message; }
    }
    if (error) throw Error(error);
    const stats = await receiver.pc.getStats();
    const inbound = [...stats.values()].find(s=>s.type === 'inbound-rtp');
    const codec = stats.get(inbound?.codecId)?.mimeType;
    const decoded = inbound?.framesDecoded;
    const ok = colors.size === 2 && codec?.toLowerCase() === 'video/' + codecName && decoded >= 2;
    Object.assign(diagnostics,{draws:count,paused:video.paused,readyState:video.readyState,
      videoSize:[video.videoWidth,video.videoHeight],received:inbound?.framesReceived});
    return {ok,colors:[...colors],codec,decoded,efficient:inbound?.powerEfficientDecoder,diagnostics};
  } catch (e) { return {ok:false,error:e.message,diagnostics}; }
  finally {
    clearInterval(timer);
    worker?.terminate();
    if (workerURL) URL.revokeObjectURL(workerURL);
    copy?.stop();
    receiver.close();
    publisher.close();
    track?.stop();
    video.srcObject = null;
    video.remove();
  }
}

export async function run(loopback = false) {
  const media = Object.create(RoomMedia.prototype);
  const format = {width:2560,height:1440,fps:60};
  const av1 = await media.decoderInfo('av1',format);
  const hevc = await media.decoderInfo('h265',format);
  const watch = await media.decodeState({codec:'av1',format:{width:3840,height:2160,fps:60}});
  const webCodecs = [await decode('prefer-hardware')];
  if (!webCodecs[0].ok) webCodecs.push(await decode('no-preference'));
  const vt = {av1:window.noiseMac.av1HardwareDecode,hevc:window.noiseMac.hevcHardwareDecode};
  const rtc = preferredCodecs('video','av1').map(c=>c.mimeType);
  const verified = vt.av1 === true && av1?.supported === true && av1.powerEfficient === true &&
    watch === null && webCodecs[0].ok === true;
  return {vt,rtc,av1,hevc,watch,webCodecs,verified,
    loopback:loopback ? await localRtp('av1') : undefined,
    hevcLoopback:loopback ? await localRtp('h265') : undefined};
}
