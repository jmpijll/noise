// Rust owns the picture. The page keeps the controls, voice and game audio.
// No frame data crosses the WebView bridge.
const bridge = () => globalThis.window?.__noiseDesktop;

export function nativeCodecs(media) {
  const desktop = bridge();
  if (media.nativePlayback === false || !media.getNativeCredentials || desktop?.platform !== 'windows' ||
      !['nativeWatchCodecs','startNativeWatch','placeNativeWatch','stopNativeWatch']
        .every(k => typeof desktop[k] === 'function')) return null;
  if (media.nativeRetryAfter > performance.now()) return null;
  const pending = media.nativeDecoders ??= (async () => {
    let timer;
    try {
      const result = await Promise.race([desktop.nativeWatchCodecs(),
        new Promise(resolve => { timer = setTimeout(() => resolve(null), 9000); })]);
      return Array.isArray(result) ? new Set(result) : null;
    } catch { return null; }
    finally { clearTimeout(timer); }
  })();
  return pending.then(codecs => {
    if (codecs) media.nativeRetryAfter = 0;
    if (!codecs && media.nativeDecoders === pending) {
      media.nativeDecoders = null;
      media.nativeRetryAfter = performance.now() + 15000;
    }
    return codecs;
  });
}

// A native child window normally covers every HTML overlay. Cut holes for
// the actual controls and clip against scrolling ancestors in client pixels.
export function panelLayout(video) {
  const visible = el => el.checkVisibility({opacityProperty:true,visibilityProperty:true});
  const fullscreen = document.fullscreenElement;
  if (document.hidden || !video.isConnected || !visible(video) ||
      (fullscreen && !fullscreen.contains(video))) return null;
  const picture = video.parentElement;
  const scale = window.devicePixelRatio || 1;
  const edges = ({left,top,right,bottom}) => [Math.floor(left*scale), Math.floor(top*scale),
    Math.ceil(right*scale), Math.ceil(bottom*scale)];
  const rect = edges(video.getBoundingClientRect());
  let [x,y,r,b] = rect;
  // Fullscreen moves the element into the top layer. Its DOM ancestors
  // still report their old room bounds but no longer clip the picture.
  const stop = fullscreen?.parentElement;
  for (let box = picture; box && box !== stop; box = box.parentElement) {
    const css = getComputedStyle(box);
    if (css.visibility === 'hidden' || css.opacity === '0') return null;
    const [l,t,a,z] = edges(box.getBoundingClientRect());
    if (css.overflowX !== 'visible') { x = Math.max(x,l); r = Math.min(r,a); }
    if (css.overflowY !== 'visible') { y = Math.max(y,t); b = Math.min(b,z); }
  }
  if (r <= x || b <= y) return null;
  const holes = [];
  const overlays = document.querySelectorAll('dialog[open], :popover-open, [role="menu"], [role="dialog"], .stream-toast, .tooltip, .context-menu, .sharing-menu, .stream-sheet, #settings-toast, .drawer, .chat-panel, [role="alert"]');
  for (const item of new Set([...(fullscreen === video || !picture ? [] : picture.children),...overlays])) {
    if (item === video || item.contains(video) || !visible(item)) continue;
    if (item.matches('dialog:modal')) return null;
    if (fullscreen && !fullscreen.contains(item) && !item.closest(':popover-open')) continue;
    const [l,t,a,z] = edges(item.getBoundingClientRect());
    if (l < r && t < b && a > x && z > y) holes.push([l,t,a,z]);
  }
  return holes.length > 48 ? null : {rect, clip:[x,y,r,b], holes};
}

export function startNativeView(media, view, {ready, fallback, ended}) {
  const desktop = bridge();
  const id = crypto.randomUUID();
  const {channel, track, video, figure} = view;
  const pop = figure.querySelector('[data-stream-action=pop]');
  const oldPop = pop.disabled;
  let stalledSamples = 0, lastFrames = 0, pauseFrames = 0;
  let closed = false, started = false, previous, timer, observer, refresh, lastLayout, frame;
  const current = () => !closed && !view.stopping && media.watching.get(view.key) === view;
  const stop = () => {
    if (closed) return;
    closed = true;
    clearTimeout(timer);
    clearInterval(refresh);
    if (frame) cancelAnimationFrame(frame);
    observer?.disconnect();
    window.removeEventListener('noise-native-watch', onUpdate);
    for (const type of changes) window.removeEventListener(type, schedule, true);
    pop.disabled = oldPop;
    figure.classList.remove('native-playback');
    delete video.dataset.nativeRatio;
    desktop.stopNativeWatch({id}).catch(() => {});
  };
  const fail = () => {
    if (!current()) return;
    stop();
    fallback();
  };
  const position = () => {
    frame = null;
    if (!current() || !started) return;
    const layout = view.paused ? null : panelLayout(video);
    const signature = JSON.stringify(layout);
    if (signature === lastLayout) return;
    lastLayout = signature;
    desktop.placeNativeWatch({id, layout}).catch(() => {
      // A late position request can race the terminal event. Retry once
      // before abandoning a live picture on a persistent placement fault.
      if (current() && signature === lastLayout)
        desktop.placeNativeWatch({id, layout}).catch(() => { if (signature === lastLayout) fail(); });
    });
  };
  function schedule() {
    if (!frame && started && current()) frame = requestAnimationFrame(position);
  }
  const changes = ['scroll','resize','fullscreenchange','visibilitychange','toggle','close','noise-desktop-chrome'];
  const onUpdate = ({detail}) => {
    if (detail?.id !== id || !current()) return;
    if (detail.event === 'ended') { stop(); ended(); return; }
    if (detail.event !== 'frame') { fail(); return; }
    const {width,height,frames,watchId,presented,elapsedMs,bytes,keys} = detail;
    if (!(width > 0 && height > 0 && Number.isSafeInteger(frames) && frames > 0)) return;
    lastFrames = frames;
    const now = Number.isFinite(elapsedMs) ? elapsedMs : performance.now();
    const intervalMs = previous ? now - previous.now : 0;
    const fps = intervalMs >= 500 && intervalMs < 4000 && frames >= previous.frames
      ? Math.round((frames - previous.frames) * 1000 / intervalMs) : null;
    // Count only frames actually accepted by DXGI. Hidden or occluded
    // windows can decode normally without presenting any new pictures.
    const hidden = document.hidden || detail.occluded === true || lastLayout === 'null';
    const compositorFps = !hidden && fps !== null && Number.isSafeInteger(presented) &&
      Number.isSafeInteger(previous.presented) && presented >= previous.presented
      ? Math.round((presented - previous.presented) * 1000 / intervalMs) : null;
    const mbps = fps !== null && Number.isSafeInteger(bytes) && bytes >= previous.bytes
      ? (bytes - previous.bytes) * 8 / (intervalMs * 1000) : null;
    const stalled = !hidden && ((fps === 0 && mbps > 0) || (fps > 0 && compositorFps === 0));
    if (!previous || intervalMs >= 500) previous = {now,frames,presented,bytes};
    view.nativeWatchId = watchId;
    view.stats = {width,height,fps,compositorFps,intervalMs,mbps,keyFrames:keys,codec:track.codec.toUpperCase(),hw:true,
      path:'Windows · NVDEC',sustainedFreeze:stalled,
      playbackState:hidden ? 'hidden' : stalled ? 'stalled' : fps === 0 ? 'static' : 'active'};
    // A static screen is valid. Only give up on a live, visible decoder
    // that repeatedly fails to turn arriving data into pictures.
    stalledSamples = stalled ? stalledSamples + 1 : 0;
    if (stalledSamples >= 4) { fail(); return; }
    const ratio = String(width / height);
    if (video.dataset.nativeRatio !== ratio) {
      video.dataset.nativeRatio = ratio;
      media.fitStreams();
    }
    if (!started) {
      started = true;
      clearTimeout(timer);
      figure.classList.add('native-playback');
      // Browser PiP requires an HTML video track. The native GPU surface
      // has no browser MediaStream. Fullscreen and theater stay available.
      pop.disabled = true;
      ready();
      observer = new ResizeObserver(schedule);
      observer.observe(video);
      for (const type of changes) window.addEventListener(type, schedule, true);
      // Also catch a reflow with no resize or scroll (menus, grid docking).
      refresh = setInterval(position, 250);
    }
    clearTimeout(timer);
    if (!view.track.paused) timer = setTimeout(fail, 7000);
    if (view.resumeFrame && frames > pauseFrames) view.resumeFrame();
    media.paintChip(view);
    if (!view.statsBox.hidden) media.paintViewStats(view);
    media.reportQuality?.(media.rooms.get(channel), view, view.publication, false);
    schedule();
  };
  window.addEventListener('noise-native-watch', onUpdate);
  const pause = paused => {
    clearTimeout(timer);
    if (paused) {
      pauseFrames = lastFrames;
      position();
    } else timer = setTimeout(fail, started ? 7000 : 15000);
  };
  if (!view.track.paused) timer = setTimeout(fail, 15000);
  try {
    desktop.startNativeWatch({id,channel,track:track.track,generation:track.generation,
      codec:track.codec,...media.getNativeCredentials()}).catch(fail);
  } catch { queueMicrotask(fail); }
  return {stop,pause};
}
