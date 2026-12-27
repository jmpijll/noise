// The Go live sheet and share state of the client (src/browser/streaming.mjs,
// screen-share.mjs) with the Windows app's v1 bridge replaced by a fake, in
// a headless browser: the framed picker's own Go live is the only way to
// confirm a source, the sheet keeps the Windows picker reachable until the
// frame is there (a frame that never loads included), App audio stays
// requested for the Windows picker and its notice reaches the menu, and an
// in-place sign-out or lost room retires the app's native state, also a
// selection left after its sheet closed.
// Run: node --test --test-isolation=none scripts/test-desktop-sheet.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import { launchBrowser } from './browser/cdp.mjs';
import { testStreamReplacement } from './browser/stream-replacement.mjs';

const dir = new URL('../src/browser/', import.meta.url);
const types = {
  '.html': 'text/html',
  '.mjs': 'text/javascript',
  '.js': 'text/javascript',
  '.css': 'text/css',
  '.json': 'application/json',
  '.webmanifest': 'application/manifest+json',
  '.svg': 'image/svg+xml',
};
const requestedMotion = process.env.NOISE_TEST_MOTION || 'both';
const motionSettings = requestedMotion === 'both' ? ['no-preference', 'reduce'] : [requestedMotion];
assert.ok(motionSettings.every((m) => m === 'no-preference' || m === 'reduce'), `invalid NOISE_TEST_MOTION: ${requestedMotion}`);
// The bundled frame URL points at a port nothing listens on: the frame
// never loads, as with a blocked or missing bundle.
const DEAD_FRAME = 'https://127.0.0.1:1/picker.html';
const HOST = `<!doctype html><html><head>
${['tokens','client','live','room-media','streaming','mobile'].map(name=>'<link rel="stylesheet" href="/'+name+'.css">').join('')}
</head><body>
<button id="from">Share</button>
<script>
window.calls = [];
window.NoiseShell = { showFrom: (box) => box.showPopover?.() };
window.__noiseDesktop = {
  platform: 'windows',
  getState: async () => ({ nativeShareAvailable: true, streaming: { version: 1, codecs: ['av1'], encoder: 'NVENC', hdr: false,
    pickerFrame: '${DEAD_FRAME}', previewFrame: 'https://127.0.0.1:1/preview.html' } }),
  openSharePicker: async () => { calls.push(['openSharePicker']); return 'picker-1'; },
  closeSharePicker: async (id) => { calls.push(['closeSharePicker', id]); },
  listShareSources: async () => { throw new Error('Sources are listed in the picker'); },
  selectShareSource: async (id) => { calls.push(['selectShareSource', id]); return { handle: 'h1', kind: window.fakeKind || 'window', title: 'Code' }; },
  startNativeShare: async (o) => { calls.push(['startNativeShare', o]); return { shareId: 'n1' }; },
  stopNativeShare: async (o) => { calls.push(['stopNativeShare', o]); },
  updateNativeShare: async () => ({ state: 'ready' }),
  cancelShareUpdate: async () => {},
  retireShares: async (o) => { calls.push(o ? ['retireShares', o] : ['retireShares']); },
};
</script>
<script type="module">
import { ScreenShare } from '/screen-share.mjs';
window.make = async () => {
  const store = { cancel: new AbortController(), host: async () => ({ tracks: [] }) };
  const share = new ScreenShare(store, undefined, () => ({ pin: 'p', session: 's' }));
  share.room = () => ({ name: 'Lounge', tracks: [], members: new Map(), streaming: false });
  share.memberId = () => 1;
  for (let i = 0; i < 50 && !share.caps; i++) await new Promise((r) => setTimeout(r, 10));
  return share;
};
window.ready = true;
</script></body></html>`;

for (const motion of motionSettings) test(`Go live sheet with the Windows app bridge (${motion === 'reduce' ? 'reduced motion' : 'normal motion'})`, { timeout: 180000 }, async (t) => {
  const server = http.createServer((req, res) => {
    const path = new URL(req.url, 'http://x').pathname;
    if (path === '/host.html') { res.writeHead(200, { 'Content-Type': 'text/html' }); return res.end(HOST); }
    if (path === '/client' || path === '/client/') {
      res.writeHead(200, { 'Content-Type': 'text/html' });
      return res.end(fs.readFileSync(new URL('index.html', dir)));
    }
    if (path === '/client/version.json') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      return res.end('{"build":"","windows":"2.0.0"}');
    }
    const rel = path.startsWith('/client/') ? path.slice('/client/'.length) : path.slice(1);
    const ext = rel.includes('.') ? rel.slice(rel.lastIndexOf('.')) : '';
    if (!/^(?:vendor\/)?[a-z0-9.-]+\.(mjs|js|css|json|webmanifest|svg)$/.test(rel) || !types[ext] || !fs.existsSync(new URL(rel, dir))) {
      res.writeHead(404);
      return res.end();
    }
    res.writeHead(200, { 'Content-Type': types[ext] });
    res.end(fs.readFileSync(new URL(rel, dir)));
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const browser = await launchBrowser({ label: `sheet-${motion}` });
  const run = (expression) => browser.evaluate(`(async () => { ${expression} })()`);
  const waitFor = async (what, expression) => {
    for (let i = 0; i < 100; i++) {
      if (await browser.evaluate(expression).catch(() => false)) return;
      await new Promise((r) => setTimeout(r, 30));
    }
    assert.fail(`${what}: ${expression} / ${browser.pageErrors.slice(-2).join(', ')}`);
  };
  try {
    await browser.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: motion }] });
    await browser.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
    await browser.navigate(`http://127.0.0.1:${server.address().port}/host.html`);
    await waitFor('client modules', 'window.ready === true');
    assert.equal(await browser.evaluate(`matchMedia('(prefers-reduced-motion: reduce)').matches`), motion === 'reduce');
    await run(`window.share = await make(); window.chosen = share.configure(5, document.getElementById('from'), 'start'); window.chosen.then((o) => { window.result = o; });`);
    await waitFor('sheet', `!!document.querySelector('.stream-sheet[open]')`);
    await waitFor('picker opened', `calls.some((c) => c[0] === 'openSharePicker')`);

    await t.test('a frame that never loads leaves the Windows picker reachable', async () => {
      await waitFor('frame fallback', `!document.querySelector('.frame-status').hidden`);
      assert.match(await browser.evaluate(`document.querySelector('.frame-status').textContent`), /Use the Windows picker/);
      assert.ok(await browser.evaluate(`document.querySelector('.frame-status .system-picker').checkVisibility()`));
    });

    await t.test('only the frame’s own Go live confirms a source', async () => {
      // The sheet's own button is not offered, and Enter in the sheet does nothing.
      assert.equal(await browser.evaluate(`document.querySelector('.stream-sheet .submit').hidden`), true);
      await run(`const s = document.querySelector('.stream-sheet'); s.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));`);
      await new Promise((r) => setTimeout(r, 100));
      assert.equal(await browser.evaluate(`calls.filter((c) => c[0] === 'selectShareSource').length`), 0);
      // The frame bound: it offers the Windows picker itself now.
      await run(`dispatchEvent(new CustomEvent('noise-desktop-picker', { detail: { pickerId: 'picker-1', action: 'ready' } }))`);
      await waitFor('fallback hidden once the frame is there', `document.querySelector('.frame-status').hidden`);
      // The user confirmed inside the frame: the sheet finishes with the handle.
      await run(`dispatchEvent(new CustomEvent('noise-desktop-picker', { detail: { pickerId: 'picker-1', action: 'confirm' } }))`);
      await waitFor('confirmed', `!!window.result`);
      assert.deepEqual(await browser.evaluate(`[result.sourceHandle, result.source, result.systemPicker]`), ['h1', { kind: 'window', title: 'Code' }, false]);
      assert.equal(await browser.evaluate('result.audioMode'), 'app');
    });

    await t.test('W91 + W239 fits the picker, touch settings and pinned footer at the minimum Windows size', async t => {
      t.after(async () => {
        await browser.send('Emulation.setTouchEmulationEnabled', {enabled:false});
        await browser.send('Emulation.setDeviceMetricsOverride', {width:1280,height:900,deviceScaleFactor:1,mobile:false});
        await run('document.querySelector(".stream-sheet[open]")?.close(); delete document.body.dataset.layout; delete document.body.dataset.chrome');
      });
      await browser.send('Emulation.setTouchEmulationEnabled', {enabled:true});
      await browser.send('Emulation.setDeviceMetricsOverride', {width:820,height:560,deviceScaleFactor:1.5,mobile:false});
      for (const framed of [true,false]) {
        await run(`
          Object.assign(document.body.dataset,{layout:'compact',chrome:'custom'});
          const s = await make();
          s.caps = {...s.caps, hdr:true, pickerFrame:${framed} ? '${DEAD_FRAME}' : null};
          window.__noiseDesktop.listShareSources = async () => ({sources:[{id:1,title:'Example',kind:'window',width:1920,height:1080}]});
          s.configure(5, document.getElementById('from'), 'start');
          dispatchEvent(new CustomEvent('noise-desktop-picker',{detail:{pickerId:'picker-1',action:'ready'}}));
        `);
        await waitFor('picker ready',framed ? "document.querySelector('.stream-sheet[open] .frame-status')?.hidden" : "!!document.querySelector('.stream-sheet[open] .capture-source')");
        const sizes = await run(`
          const sheet=document.querySelector('.stream-sheet[open]'), q=sel=>sheet.querySelector(sel);
          await Promise.all(sheet.getAnimations().map(a=>a.finished));
          const body=q('.share-body'), rect=e=>e.getBoundingClientRect();
          const state={
            coarse:matchMedia('(pointer:coarse)').matches,
            height:rect(sheet).height, clearance:innerWidth-138-rect(q('.dismiss')).right,
            scroll:body.scrollHeight-body.clientHeight, qualityHidden:q('.share-quality').hidden,
            submitHidden:q('.submit').hidden,
            frame:rect(q('.source-frame')).height, actions:[...sheet.querySelectorAll('button,select,label')].filter(e=>e.checkVisibility() && (rect(e).width<44 || rect(e).height<44)).map(e=>e.outerHTML),
          };
          // Switching to All PC audio reveals the W140 warning and confirmation step.
          const sel=q('.share-audio select'); sel.value='system'; sel.dispatchEvent(new Event('change'));
          state.wideWarning=q('.share-audio').classList.contains('all-audio');
          state.wideConfirm=${framed} ? new URLSearchParams((q('.source-frame').getAttribute('src')||'#').split('#')[1]).get('confirm')==='1' : !q('.submit').hidden;
          sheet.close();
          return state;
        `);
        assert.ok(sizes.coarse && sizes.height<=520 && sizes.clearance>=8 && !sizes.scroll, JSON.stringify(sizes));
        assert.equal(sizes.qualityHidden, true, 'W239 hides Quality in the picker');
        assert.equal(sizes.submitHidden, true, 'W239 hides Go live in one-choice mode');
        assert.equal(sizes.wideWarning, true, 'W140 warning for All PC audio');
        assert.equal(sizes.wideConfirm, true, 'W140 asks for confirmation on All PC audio');
        assert.deepEqual(sizes.actions,[]);
        assert.equal(sizes.frame,framed ? 268 : 0);
      }
      // Quality mode (from Change / Sharing menu) still keeps the 46 px 4-segment row and pinned footer.
      const qualitySizes = await run(`
        Object.assign(document.body.dataset,{layout:'compact',chrome:'custom'});
        const s = await make();
        s.active = {channel:5,live:true,nativePending:true,startId:'q1',nativeId:'n1',options:{preset:'Auto',resolution:1440,fps:60,bitrate:15,codec:'av1',audioMode:'app',maintainFps:true}};
        s.configure(5, document.getElementById('from'), 'quality');
        const sheet=document.querySelector('.stream-sheet[open]'), q=sel=>sheet.querySelector(sel);
        await Promise.all(sheet.getAnimations().map(a=>a.finished));
        const body=q('.share-body'), rect=e=>e.getBoundingClientRect();
        const state={
          quality:rect(q('.share-presets')).height,
          labels:[...sheet.querySelectorAll('.share-presets button')].map(e=>[e.innerText.split('\\n').join(' '), e.getAttribute('aria-label') || e.innerText]),
          actions:[...sheet.querySelectorAll('button,select,label')].filter(e=>e.checkVisibility() && (rect(e).width<44 || rect(e).height<44)).map(e=>e.outerHTML),
        };
        q('.share-presets [aria-expanded=false]')?.click();
        if (!q('[data-preset=Custom]').checkVisibility()) throw Error('More did not reveal Custom');
        q('[data-preset=Custom]').click(); body.scrollTop=body.scrollHeight;
        state.pinned=rect(q('footer')).bottom<=innerHeight && rect(q('header')).top>=0;
        state.footer=rect(q('footer')).top;
        body.scrollTop=0; state.stable=state.footer===rect(q('footer')).top;
        sheet.close(); s.active=null;
        return state;
      `);
      assert.equal(qualitySizes.quality, 46);
      assert.deepEqual(qualitySizes.labels,['Data saver 720p30','Balanced 1080p60','High 1440p60','More'].map(label=>[label,label]));
      assert.deepEqual(qualitySizes.actions,[]);
      assert.ok(qualitySizes.pinned && qualitySizes.stable, JSON.stringify(qualitySizes));
    });

    await t.test('W239: browser goes live after the picker, shows timed Change/Stop summary, and asks only for wider sound', async t => {
      t.after(async () => {
        await browser.send('Emulation.setDeviceMetricsOverride', {width:1280,height:900,deviceScaleFactor:1,mobile:false});
        await run('document.querySelector(".stream-sheet[open]")?.close(); document.querySelectorAll(".stream-toast,.share-live-slot").forEach(e=>e.remove());');
      });
      const result = await run(`
        const { ScreenShare } = await import('/screen-share.mjs');
        const origMd = navigator.mediaDevices, origPc = window.RTCPeerConnection, origRtp = window.RTCRtpSender;
        const makeTrack = (kind, extra = {}) => Object.assign(new EventTarget(), {
          kind, readyState: 'live', enabled: true, label: kind === 'video' ? 'Starfall' : 'audio',
          stopped: false,
          stop() { this.stopped = true; this.readyState = 'ended'; },
          applyConstraints: async () => {},
          getSettings: () => ({ width: 1280, height: 720, ...extra }),
        });
        let nextTracks = () => [makeTrack('video', { displaySurface: 'browser' }), makeTrack('audio')];
        Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: {
          getSupportedConstraints: () => ({}),
          getDisplayMedia: async () => {
            const tracks = nextTracks();
            return {
              getVideoTracks: () => tracks.filter(t => t.kind === 'video'),
              getAudioTracks: () => tracks.filter(t => t.kind === 'audio'),
              getTracks: () => tracks,
              removeTrack(tr) { const i = tracks.indexOf(tr); if (i >= 0) tracks.splice(i, 1); },
            };
          },
        }});
        window.RTCRtpSender = { getCapabilities: kind => ({ codecs: [{ mimeType: kind === 'video' ? 'video/VP8' : 'audio/opus' }] }) };
        const fakePeerStart = async function(entries, connected) {
          this.pc = {
            getSenders: () => entries.map(e => ({ track: e.track, getParameters: () => ({ encodings: [{ maxBitrate: 10e6, maxFramerate: 60 }] }), setParameters: async () => {}, replaceTrack: async () => {} })),
            close() {},
          };
          await connected();
        };
        const { Peer } = await import('/room-media.mjs');
        const origStart = Peer.prototype.start;
        Peer.prototype.start = fakePeerStart;
        const store = { cancel: new AbortController(), host: async () => ({ tracks: [] }) };
        const share = new ScreenShare(store, { fps: 60, audio: true, bitrate: 0, resolution: 1440, codec: 'vp8' });
        share.room = () => ({ name: 'Squad up', tracks: [], members: new Map(), streaming: false });
        share.memberId = () => 1;
        share.bannerParent = () => document.body;
        share.summaryMs = 150;
        const from = document.getElementById('from');
        try {
          // 1) Tab with audio goes live at once without opening stream-sheet, and shows summary.
          const livePromise = share.begin(5, from);
          const ok = await livePromise;
          const sheetOpenedForTab = !!document.querySelector('.stream-sheet[open]');
          const toastEl = document.querySelector('.stream-toast[data-kind="share-live"]');
          const summaryText = toastEl?.innerText || '';
          // Focus keeps the summary open past summaryMs.
          const changeBtn = toastEl?.querySelector('.share-summary-change');
          changeBtn?.focus();
          await new Promise(r => setTimeout(r, 240));
          const stayedWhileFocused = !!toastEl?.isConnected;
          // Clicking Change opens the Sharing menu and dismisses the summary.
          changeBtn?.click();
          const menuOpened = !!share.menu?.matches(':popover-open');
          const summaryGoneAfterChange = !toastEl?.isConnected;
          share.menu?.hidePopover();
          // 2) Restart and test auto-dismiss when neither hovered nor focused, plus Stop button.
          share.stop();
          share.summaryMs = 120;
          await share.begin(5, from);
          const t2 = document.querySelector('.stream-toast[data-kind="share-live"]');
          await new Promise(r => setTimeout(r, 240));
          const fadedAfterTimeout = !t2?.isConnected;
          // 3) Monitor WITH audio triggers the wider-sound sheet (no Quality), Cancel sends nothing.
          share.stop();
          nextTracks = () => [makeTrack('video', { displaySurface: 'monitor' }), makeTrack('audio')];
          const widePending = share.begin(5, from);
          for (let i = 0; i < 50 && !document.querySelector('.stream-sheet[open]'); i++) await new Promise(r => setTimeout(r, 15));
          const wideSheet = document.querySelector('.stream-sheet[open]');
          const wideInfo = wideSheet ? {
            open: true,
            qualityHidden: wideSheet.querySelector('.share-quality').hidden,
            allAudio: wideSheet.querySelector('.share-audio').classList.contains('all-audio'),
            warning: wideSheet.querySelector('.share-audio-detail').textContent,
          } : { open: false };
          wideSheet?.querySelector('.cancel').click();
          const wideCancelled = await widePending;
          // 4) Monitor WITHOUT audio goes live immediately without a sheet.
          nextTracks = () => [makeTrack('video', { displaySurface: 'monitor' })];
          share.summaryMs = 5000;
          const silentOk = await share.begin(5, from);
          const silentText = document.querySelector('.stream-toast[data-kind="share-live"]')?.innerText || '';
          // Stop button stops the share.
          document.querySelector('.stream-toast[data-kind="share-live"] .share-summary-stop')?.click();
          const stoppedBySummary = !share.active && !document.querySelector('.stream-toast[data-kind="share-live"]');
          // 5) Source that closes at once fails cleanly.
          nextTracks = () => [Object.assign(makeTrack('video', { displaySurface: 'window' }), { readyState: 'ended' })];
          const endedOk = await share.begin(5, from);
          // 6) Docking liveSummary into .share-live-slot when no floating gap fits does not spin the MutationObserver.
          const stage = document.createElement('section');
          stage.className = 'voice-stage';
          stage.style.cssText = 'position:fixed;inset:0;display:flex;flex-direction:column;';
          const filler = document.createElement('div');
          filler.className = 'voice-participant';
          filler.style.cssText = 'flex:1;min-height:100vh;width:100vw;';
          const dock = document.createElement('div');
          dock.className = 'call-dock';
          dock.style.cssText = 'height:56px;width:100vw;';
          stage.append(filler, dock);
          document.body.append(stage);
          let slotMutations = 0;
          const mo = new MutationObserver(() => { slotMutations++; });
          mo.observe(document.body, { childList: true, subtree: true });
          let docked = false, elapsedMs = 0;
          try {
            nextTracks = () => [makeTrack('video', { displaySurface: 'browser' }), makeTrack('audio')];
            share.summaryMs = 5000;
            const t0 = performance.now();
            await share.begin(5, from);
            await new Promise(r => setTimeout(r, 60));
            elapsedMs = performance.now() - t0;
            docked = !!stage.querySelector('.share-live-slot > [data-kind="share-live"]');
          } finally {
            mo.disconnect();
            share.stop();
            stage.remove();
          }
          return { ok, sheetOpenedForTab, summaryText, stayedWhileFocused, menuOpened, summaryGoneAfterChange,
            fadedAfterTimeout, wideInfo, wideCancelled, silentOk, silentText, stoppedBySummary, endedOk,
            docked, slotMutations, elapsedMs };
        } finally {
          share.close();
          Peer.prototype.start = origStart;
          window.RTCRtpSender = origRtp;
          window.RTCPeerConnection = origPc;
          Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: origMd });
        }
      `);
      assert.equal(result.ok, true);
      assert.equal(result.sheetOpenedForTab, false);
      assert.match(result.summaryText, /Live in Squad up/);
      assert.match(result.summaryText, /Starfall · tab audio/);
      assert.equal(result.stayedWhileFocused, true);
      assert.equal(result.menuOpened, true);
      assert.equal(result.summaryGoneAfterChange, true);
      assert.equal(result.fadedAfterTimeout, true);
      assert.deepEqual(result.wideInfo.open && result.wideInfo.qualityHidden && result.wideInfo.allAudio, true, JSON.stringify(result.wideInfo));
      assert.match(result.wideInfo.warning, /shared screen/);
      assert.equal(result.wideCancelled, false);
      assert.equal(result.silentOk, true);
      assert.match(result.silentText, /video only/);
      assert.equal(result.stoppedBySummary, true);
      assert.equal(result.endedOk, false);
      assert.equal(result.docked, true);
      assert.ok(result.slotMutations < 20, 'docking liveSummary must not spin MutationObserver: ' + result.slotMutations);
      assert.ok(result.elapsedMs < 1000, 'docking liveSummary must not block the main thread: ' + result.elapsedMs);
    });

    await t.test('W239 soundOff: sound turned off in a browser share stays off across two source changes', async t => {
      t.after(async () => {
        await run('document.querySelector(".stream-sheet[open]")?.close(); document.querySelectorAll(".stream-toast,.share-live-slot,.share-switch").forEach(e=>e.remove());');
      });
      const result = await run(`
        const { ScreenShare } = await import('/screen-share.mjs');
        const { Peer } = await import('/room-media.mjs');
        const origMd = navigator.mediaDevices, origRtp = window.RTCRtpSender, origStart = Peer.prototype.start;
        const makeTrack = (kind, extra = {}) => Object.assign(new EventTarget(), {
          kind, readyState: 'live', enabled: true, label: kind === 'video' ? 'Tab' : 'audio',
          stopped: false,
          stop() { this.stopped = true; this.readyState = 'ended'; },
          applyConstraints: async () => {},
          getSettings: () => ({ width: 1280, height: 720, ...extra }),
        });
        const requests = [];
        let nextSurface = 'browser', includeAudio = true, forceAudioTrack = false;
        Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: {
          getSupportedConstraints: () => ({}),
          getDisplayMedia: async (opts) => {
            requests.push(opts.audio);
            const tracks = [makeTrack('video', { displaySurface: nextSurface })];
            if (includeAudio && (opts.audio || forceAudioTrack)) tracks.push(makeTrack('audio'));
            return {
              getVideoTracks: () => tracks.filter(t => t.kind === 'video'),
              getAudioTracks: () => tracks.filter(t => t.kind === 'audio'),
              getTracks: () => tracks,
              removeTrack(tr) { const i = tracks.indexOf(tr); if (i >= 0) tracks.splice(i, 1); },
            };
          },
        }});
        window.RTCRtpSender = { getCapabilities: kind => ({ codecs: [{ mimeType: kind === 'video' ? 'video/VP8' : 'audio/opus' }] }) };
        Peer.prototype.start = async function(entries, connected) {
          const senders = entries.map(e => ({
            track: e.track,
            getParameters: () => ({ encodings: [{ maxBitrate: 10e6, maxFramerate: 60 }] }),
            setParameters: async () => {},
            replaceTrack: async function(next) { this.track = next; },
          }));
          this.pc = { getSenders: () => senders, close() {} };
          await connected();
        };
        const store = { cancel: new AbortController(), host: async () => ({ tracks: [] }) };
        const share = new ScreenShare(store, { fps: 60, audio: true, bitrate: 0, resolution: 1440, codec: 'vp8' });
        share.room = () => ({ name: 'Squad up', tracks: [], members: new Map(), streaming: false });
        share.memberId = () => 1;
        share.bannerParent = () => document.body;
        share.summaryMs = 5000;
        const from = document.getElementById('from');
        try {
          // Case 1: Turn sound off via Audio control -> 1st and 2nd source changes keep sound off.
          await share.begin(5, from);
          await share.change(share.active, { ...share.active.options, audioMode: 'off' }, 'audio');
          const afterOff = { soundOff: share.active.soundOff, audioMode: share.active.options.audioMode, mutedAudio: share.active.mutedAudio };
          forceAudioTrack = true;
          await share.changeSource(share.active, from);
          const afterFirst = { req: requests.at(-1), soundOff: share.active.soundOff, audioMode: share.active.options.audioMode, audioTracks: share.active.stream.getAudioTracks().length, senderTrack: share.active.audioSender?.track ?? null };
          await share.changeSource(share.active, from);
          const afterSecond = { req: requests.at(-1), soundOff: share.active.soundOff, audioMode: share.active.options.audioMode, audioTracks: share.active.stream.getAudioTracks().length, senderTrack: share.active.audioSender?.track ?? null };
          // R7 F5: in a browser share without sound, the Audio row stays enabled and opens the picker asking for sound again.
          forceAudioTrack = false; includeAudio = true;
          const beforeCount = requests.length;
          share.activate(5, from);
          const audioBtn = document.querySelector('.sharing-menu:popover-open [data-control=vol]');
          const audioRow = { disabled: audioBtn?.disabled, text: audioBtn?.textContent?.trim() };
          audioBtn.click();
          for (let i = 0; i < 60 && (requests.length === beforeCount || share.active?.switching); i++) await new Promise(r => setTimeout(r, 15));
          const afterAudioClick = {
            req: !!requests.at(-1),
            soundOff: share.active.soundOff,
            audioMode: share.active.options.audioMode,
            audioTracks: share.active.stream.getAudioTracks().length,
            senderKind: share.active.audioSender?.track?.kind ?? null,
          };
          share.stop();

          // Re-enabling sound via Audio while the source has audio clears soundOff so the next source change asks for sound again.
          forceAudioTrack = false;
          await share.begin(5, from);
          await share.change(share.active, { ...share.active.options, audioMode: 'off' }, 'audio');
          await share.change(share.active, { ...share.active.options, audioMode: 'source' }, 'audio');
          const afterReenable = { soundOff: share.active.soundOff, audioMode: share.active.options.audioMode };
          await share.changeSource(share.active, from);
          const afterReenableSwitch = { req: !!requests.at(-1), soundOff: share.active.soundOff, audioMode: share.active.options.audioMode };
          share.stop();

          // Case 2: Decline wider sound in the start confirmation sheet -> 1st and 2nd source changes keep sound off.
          nextSurface = 'monitor'; includeAudio = true; forceAudioTrack = false;
          const startPending = share.begin(5, from);
          for (let i = 0; i < 50 && !document.querySelector('.stream-sheet[open]'); i++) await new Promise(r => setTimeout(r, 15));
          const s1 = document.querySelector('.stream-sheet[open]');
          const sel1 = s1.querySelector('.share-audio select');
          sel1.value = 'off'; sel1.dispatchEvent(new Event('change'));
          s1.querySelector('.submit').click();
          await startPending;
          const declinedStart = { soundOff: share.active.soundOff, audioMode: share.active.options.audioMode };
          nextSurface = 'browser';
          await share.changeSource(share.active, from);
          const declinedFirst = { req: requests.at(-1), soundOff: share.active.soundOff, audioMode: share.active.options.audioMode, toast: !!document.querySelector('.stream-toast[data-kind="source-audio"]') };
          await share.changeSource(share.active, from);
          const declinedSecond = { req: requests.at(-1), soundOff: share.active.soundOff, audioMode: share.active.options.audioMode, toast: !!document.querySelector('.stream-toast[data-kind="source-audio"]') };
          share.stop();

          // Case 3: Start video-only, change to monitor with audio, decline sound in sheet -> next change stays off with no missing-sound toast.
          nextSurface = 'browser'; includeAudio = false;
          await share.begin(5, from);
          nextSurface = 'monitor'; includeAudio = true;
          const switchPending = share.changeSource(share.active, from);
          for (let i = 0; i < 50 && !document.querySelector('.stream-sheet[open]'); i++) await new Promise(r => setTimeout(r, 15));
          const s2 = document.querySelector('.stream-sheet[open]');
          const sel2 = s2.querySelector('.share-audio select');
          sel2.value = 'off'; sel2.dispatchEvent(new Event('change'));
          s2.querySelector('.submit').click();
          await switchPending;
          const declinedSwitch = { soundOff: share.active.soundOff, audioMode: share.active.options.audioMode, toast: !!document.querySelector('.stream-toast[data-kind="source-audio"]') };
          nextSurface = 'browser';
          await share.changeSource(share.active, from);
          const declinedSwitchNext = { req: requests.at(-1), soundOff: share.active.soundOff, audioMode: share.active.options.audioMode, toast: !!document.querySelector('.stream-toast[data-kind="source-audio"]') };
          share.stop();

          return { afterOff, afterFirst, afterSecond, audioRow, afterAudioClick, afterReenable, afterReenableSwitch,
            declinedStart, declinedFirst, declinedSecond, declinedSwitch, declinedSwitchNext };
        } finally {
          share.close();
          Peer.prototype.start = origStart;
          window.RTCRtpSender = origRtp;
          Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: origMd });
        }
      `);
      assert.deepEqual(result.afterOff, { soundOff: true, audioMode: 'off', mutedAudio: null });
      assert.deepEqual(result.afterFirst, { req: false, soundOff: true, audioMode: 'off', audioTracks: 0, senderTrack: null });
      assert.deepEqual(result.afterSecond, { req: false, soundOff: true, audioMode: 'off', audioTracks: 0, senderTrack: null });
      assert.equal(result.audioRow.disabled, false);
      assert.match(result.audioRow.text, /Off\s*·\s*Change source to choose sound/);
      assert.deepEqual(result.afterAudioClick, { req: true, soundOff: false, audioMode: 'source', audioTracks: 1, senderKind: 'audio' });
      assert.deepEqual(result.afterReenable, { soundOff: false, audioMode: 'source' });
      assert.deepEqual(result.afterReenableSwitch, { req: true, soundOff: false, audioMode: 'source' });
      assert.deepEqual(result.declinedStart, { soundOff: true, audioMode: 'off' });
      assert.deepEqual(result.declinedFirst, { req: false, soundOff: true, audioMode: 'off', toast: false });
      assert.deepEqual(result.declinedSecond, { req: false, soundOff: true, audioMode: 'off', toast: false });
      assert.deepEqual(result.declinedSwitch, { soundOff: true, audioMode: 'off', toast: false });
      assert.deepEqual(result.declinedSwitchNext, { req: false, soundOff: true, audioMode: 'off', toast: false });
    });

    await t.test('W86–90 keeps the lead, watch order and sender through layout changes', async t => {
      t.after(async () => {
        await browser.send('Emulation.setTouchEmulationEnabled', {enabled:false});
        await run('delete document.body.dataset.channelKind; delete document.body.dataset.layout; delete document.body.dataset.chrome');
      });
      await browser.send('Emulation.setTouchEmulationEnabled', {enabled:true});
      const header = fs.readFileSync(new URL('index.html',dir),'utf8').match(/<header class="channel-head[^]*?<\/header>/)[0];
      const state = await run(`
        const {RoomMedia} = await import('/room-media.mjs');
        const host = document.createElement('div');
        document.body.append(host);
        host.innerHTML = ${JSON.stringify(header)} + '<div class="stage-split is-voice-chat" style="height:490px"><div id="room-media"></div><div class="chat-panel"></div></div>';
        const q=sel=>host.querySelector(sel);
        Object.assign(document.body.dataset,{channelKind:'voice',layout:'compact',chrome:'custom'});
        host.style.width='756px';
        for (const el of host.querySelectorAll('#stage-header-actions > *:not(#return-to-voice-btn)')) el.hidden=false;
        const result={};
        const media = new RoomMedia({cancel:new AbortController()},1,q('#room-media'));
        const share = media.screenShare = await make();
        try {
          result.sizes=[...host.querySelectorAll('#stage-header-actions button')].filter(e=>e.checkVisibility()).map(e=>[e.id,e.offsetWidth,e.offsetHeight]);
          result.clearance=q('#channel-head').getBoundingClientRect().right-q('#stage-header-actions').getBoundingClientRect().right-138;
          result.dock=q('.chat-panel').offsetWidth;
          document.body.dataset.layout='regular';
          host.style.width='1176px';
          result.regular=[q('#stage-view-grid').offsetWidth,q('.chat-panel').offsetWidth];
          media.rooms.set(5,{channel:5,name:'Room',members:new Map(),occupants:[1,2,3],tracks:[]});
          media.selectedRoom=5; media.stage.hidden=false;
          media.call={channel:5,connected:true};
          media.drawIssue=media.syncStills=media.syncStillPublisher=media.reportDecoders=()=>{};
          media.memberBadge=()=>document.createElement('span');
          const watch=id=>{
            const figure=document.createElement('figure');
            figure.className='media-tile';figure.id=id;
            figure.innerHTML='<div class="stream-picture"></div>';
            media.tiles.append(figure); media.bindFocusTile(figure);
            media.watching.set(id,{channel:5,figure,track:{member_id:id}});
            return figure;
          };
          const a=watch('a'),b=watch('b');
          media.setStageView('grid');
          b.click();
          result.focus=media.tiles.firstElementChild.id;
          share.active={channel:5,live:true,nativePending:true,previewUrl:'data:,',title:'Long window name '.repeat(15),viewers:12,
            options:{resolution:1440,fps:60,bitrate:15},metrics:{codec:'h264',height:1440,fps:0,mbps:4.2,host_grant_kbps:15000}};
          media.drawStage();
          result.strip=[media.tiles.children.length,media.tiles.firstElementChild.id,media.senderTile.parentElement===media.participants,media.senderTile.offsetHeight];
          media.senderTile.click();
          result.menu=share.menu.matches(':popover-open') && [...share.menu.querySelectorAll('button')].every(e=>e.offsetHeight>=44);
          const escape=()=>document.activeElement.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true,cancelable:true}));
          escape();
          result.stripReturn=document.activeElement===media.senderTile;
          media.setStageView('grid'); result.equal=media.tiles.firstElementChild.id;
          media.setStageView('stream'); result.returned=media.tiles.firstElementChild.id;
          a.remove(); media.watching.delete('a'); media.drawStage();
          result.staged=media.senderTile.parentElement===media.tiles;
          const chip=q('.sender-chip');
          result.chip=[chip.offsetWidth>=44,chip.offsetHeight>=44,chip.ariaLabel.includes('0 fps'),chip.ariaLabel.includes('Grant 15 Mbps')];
          const picture=media.senderTile.querySelector('.stream-picture');
          picture.style.cssText='width:126px;height:71px';
          media.fitSender();
          result.tiny=[chip.offsetWidth,chip.offsetHeight,q('.sender-top .ov.tl').checkVisibility(),q('.sender-chip svg').checkVisibility()];
          picture.style.cssText='width:283px;height:159px';
          media.fitSender();
          result.fitted=q('.sender-count').getBoundingClientRect().right<=chip.getBoundingClientRect().left && q('.sender-quality').textContent.includes('0 fps');
          chip.click();
          escape();
          result.chipReturn=document.activeElement===chip;
          media.setStageView('grid'); share.active=null; media.drawStage();
          result.survivor=media.stage.classList.contains('is-stream-focus') && !media.stage.classList.contains('stream-duo');
          return result;
        } finally { media.life.abort(); host.remove(); }
      `);
      assert.deepEqual(state.sizes.map(([id])=>id).sort(),['stage-view-grid','stage-view-stream','voice-chat-toggle','voice-invite']);
      assert.ok(state.sizes.every(([,w,h])=>w>=44 && h>=44) && state.clearance>=8,JSON.stringify(state));
      assert.deepEqual([state.dock,...state.regular],[280,78,340]);
      assert.deepEqual([state.focus,state.equal,state.returned],['b','a','b']);
      assert.deepEqual(state.strip,[2,'b',true,104]);
      assert.deepEqual(state.tiny,[44,44,false,true]);
      assert.ok(state.fitted && state.stripReturn && state.chipReturn,JSON.stringify(state));
      assert.ok(state.staged && state.menu && state.survivor && state.chip.every(Boolean),JSON.stringify(state));
    });

    await t.test('a full display never silently turns app audio into PC audio', async () => {
      await run("window.fakeKind='screen'");
      for (const [preference, choice, expected] of [[true,null,'off'],[true,'system','system'],[false,null,'off']]) {
        await run(`share.preferences.audio=${preference}; window.result=null;
          share.configure(5, document.getElementById('from'), 'start').then(o=>{ window.result=o; })`);
        await waitFor('audio choices', "!!document.querySelector('.stream-sheet[open] .share-audio select')");
        const select = "document.querySelector('.share-audio select')";
        assert.equal(await browser.evaluate(select+'.value'), preference ? 'app' : 'off');
        if (choice) await run(`const s=${select};s.value='${choice}';s.dispatchEvent(new Event('change'))`);
        const description = await browser.evaluate("document.getElementById('share-audio-detail').innerText");
        assert.doesNotMatch(description, /mic stays separate/);
        assert.match(description, choice ? /notifications except Noise/ : preference ? /Full screens share video only/ : /Video only/);
        await run("dispatchEvent(new CustomEvent('noise-desktop-picker',{detail:{pickerId:'picker-1',action:'confirm'}}))");
        await waitFor('display confirmed','!!window.result');
        assert.equal(await browser.evaluate('result.audioMode'),expected);
      }
      await run("delete window.fakeKind; share.preferences.audio=true");
    });

    await t.test('saved Windows limits keep adaptation until the user chooses a rate', async () => {
      const modes = await run(`
        const from = document.getElementById('from'), bridge=window.__noiseDesktop;
        const events=[], update=bridge.updateNativeShare;
        const record = o=>events.push([o.mode,o.kbps,o.resolution]);
        bridge.updateNativeShare=async o=>{record(o);return {state:'ready'};};
        try {
          for (const [bitrate,choice] of [[0,''],[25,''],[25,'rate'],[25,'720p30'],[25,'1080p60'],[25,'Auto']]) {
            const s=await make();
            s.preferences={...s.preferences,resolution:1080,fps:60,bitrate,codec:'av1'};
            s.bannerParent=()=>document.body;
            const pick=s.configure(5,from,'start');
            await new Promise(r=>setTimeout(r,10));
            if(choice==='rate') {
              const field=s.sheet.querySelectorAll('.share-custom select')[3];
              field.value='20';field.dispatchEvent(new Event('change'));
            } else if(choice) s.sheet.querySelector('[data-preset="'+choice+'"]').click();
            dispatchEvent(new CustomEvent('noise-desktop-picker',{detail:{pickerId:'picker-1',action:'confirm'}}));
            const opts=await pick;
            await s.start(5,opts,from);
            record(calls.filter(([op])=>op==='startNativeShare').at(-1)[1]);
            s.active.live=true;
            await s.change(s.active,{...s.active.options},'quality');
            await s.change(s.active,{...s.active.options},'source');
            s.stop();
          }
          return events;
        } finally { bridge.updateNativeShare=update; }
      `);
      assert.deepEqual(modes,[['auto',12000,1080],['auto',25000,1080],['manual',20000,1080],
        ['manual',8000,720],['manual',12000,1080],['auto',15000,1440]].flatMap(row=>[row,row,row]));
    });

    await t.test('the saved HDR choice applies only to AV1 on a card that supports it', async () => {
      const colors = await run(`
        const seen = [], from = document.getElementById('from');
        for (const [hdr,card,codec] of [[true,true,'av1'],[true,true,'h264'],[true,false,'av1'],[false,true,'av1'],[true,true,'auto']]) {
          const s = await make();
          s.caps = {...s.caps, hdr:card, codecs:codec === 'h264' ? ['av1','h264'] : ['av1']};
          s.preferences = {...s.preferences, hdr};
          await s.start(5,{resolution:1440,fps:60,bitrate:15,codec,audioMode:'off',preset:'Auto'},from);
          const sent = calls.filter(([op])=>op==='startNativeShare').at(-1)[1];
          seen.push([sent.color, s.active.options.hdr]);
          s.stop();
        }
        return seen;
      `);
      assert.deepEqual(colors,[['hdr',true],['sdr',false],['sdr',false],['sdr',false],['hdr',true]]);
    });

    await t.test('W141-W143 mute survives a handoff, stale actions expire and resume scopes stay separate', async () => {
      const result = await run(`
        const s = await make(), from = document.getElementById('from'), bridge = window.__noiseDesktop;
        const update = bridge.updateNativeShare, sent = [], saved = [];
        const source = {kind:'window',title:'Launcher'};
        const a = s.active = {channel:5,live:true,nativePending:true,startId:'start',nativeId:'share',source,
          options:{source,preset:'Auto',audioMode:'app',fps:60,bitrate:15,resolution:1440,codec:'av1'}};
        s.bannerParent = () => document.body;
        const status = detail => s.nativeStatus({state:'metrics',startId:'start',shareId:'share',...detail});
        const game = revision => status({sourceChanged:true,title:'Orbit Rally',audioMode:'off',sourceRevision:revision,
          gameAudioAvailable:true,appAudioAvailable:true});
        const open = () => s.activate(5, from);
        const row = label => [...s.menu.querySelectorAll('button')].find(b => b.textContent.startsWith(label));
        const click = async button => { button.click(); await new Promise(resolve => setTimeout(resolve, 0)); };
        bridge.updateNativeShare = async p => {
          sent.push([p.audioMode,p.sourceRevision]);
          const result = {title:a.title,audioMode:p.audioMode,sourceRevision:a.sourceRevision,gameAudioAvailable:a.gameAudioAvailable};
          if (sent.length === 1) game(1); // New picture first, without a prior mute event.
          else status(result);
          return {...result,state:'ready'};
        };
        try {
          status({audioMode:'app',sourceRevision:0,title:'Launcher'});
          open();
          const mute = row('Mute stream audio');
          saved.push(mute.previousElementSibling === row('Audio'), mute.offsetHeight >= 44);
          await click(mute);
          const stale = s.audioToast.querySelector('button');
          saved.push(s.audioToast.innerText.includes('Orbit Rally'), a.options.audioMode, a.appAudioPaused);
          game(2);
          stale.click();
          s.audioToast.querySelector('.dismiss').click();
          saved.push(sent.length, a.options.audioMode, s.audioToast.isConnected);
          game(3);
          await click(s.audioToast.querySelector('button'));
          saved.push(a.options.audioMode, s.audioToast.isConnected);
          await s.change(a,{...a.options,audioMode:'system'},'audio');
          open(); await click(row('Mute stream audio'));
          open();
          const pc = row('Resume all PC audio');
          saved.push(pc.nextElementSibling.textContent, pc.offsetHeight >= 44 && pc.nextElementSibling.id === pc.getAttribute('aria-describedby'));
          await click(row('Share Orbit Rally audio only'));
          await s.change(a,{...a.options,audioMode:'system'},'audio');
          open(); await click(row('Mute stream audio'));
          open(); await click(row('Resume all PC audio'));
          saved.push(a.options.audioMode);
          status({audioMode:'app',audioSource:'custom',audioTitle:'Music',sourceRevision:3});
          open(); await click(row('Mute stream audio'));
          game(4);
          saved.push(!!s.audioToast?.isConnected, a.options.audioMode);
          await s.change(a,{...a.options,audioMode:'app'},'audio');
          open(); await click(row('Mute stream audio'));
          game(5);
          const ended = s.audioToast.querySelector('button');
          s.stop(); ended.click();
          return {sent,saved};
        } finally { bridge.updateNativeShare=update; s.close(); }
      `);
      assert.deepEqual(result.saved, [true,true,true,'off',false,1,'off',false,'app',false,
        'Viewers hear all apps and notifications except Noise.',true,'system',false,'off']);
      assert.deepEqual(result.sent, [['off',0],['app',3],['system',3],['off',3],['app',3],
        ['system',3],['off',3],['system',3],['off',3],['app',4],['off',4]]);
    });

    await t.test('ending a muted source removes the option to restore its audio', async () => {
      assert.deepEqual(await run(`
        const s = await make(), track = new EventTarget();
        const a = s.active = {channel:5,live:true,options:{audioMode:'off'},mutedAudio:'source',
          stream:{getAudioTracks:() => [track]}};
        s.draw = () => {};
        s.observeBrowserAudio(a, track);
        track.dispatchEvent(new Event('ended'));
        s.active = null;
        s.close();
        return [a.mutedAudio,a.options.audioMode,a.status];
      `), [null,'off','Sharing picture · Source audio ended']);
    });

    await t.test('W142 and W144 notices wrap and keep controls reachable at phone width', async t => {
      t.after(async () => {
        await browser.send('Emulation.setTouchEmulationEnabled', {enabled:false});
        await browser.send('Emulation.setDeviceMetricsOverride', {width:1280,height:900,deviceScaleFactor:1,mobile:false});
        await run('delete document.body.dataset.layout; delete document.body.dataset.theme');
      });
      await browser.send('Emulation.setTouchEmulationEnabled', {enabled:true});
      await browser.send('Emulation.setDeviceMetricsOverride', {width:320,height:560,deviceScaleFactor:1.5,mobile:false});
      for (const theme of ['dark','light','contrast']) {
        const result = await run(`
          const {toast} = await import('/streaming.mjs');
          Object.assign(document.body.dataset,{layout:'phone',theme:'${theme}'});
          const check = (kind,title,detail,action,persistent) => {
            const box = toast(kind,title,detail,action,()=>{}, {persistent,dismissible:true});
            const [apply,dismiss] = box.querySelectorAll('button');
            const r = box.getBoundingClientRect();
            const fits = r.left>=0 && r.right<=innerWidth && r.top>=0 && r.bottom<=innerHeight &&
              box.scrollWidth<=box.clientWidth && [apply,dismiss].every(b=>b.offsetWidth>=44 && b.offsetHeight>=44) &&
              apply.getBoundingClientRect().top>=dismiss.getBoundingClientRect().bottom;
            dismiss.focus(); dismiss.click();
            return fits && !box.isConnected;
          };
          return [check('game-audio','A'.repeat(128)+' started','Stream audio is still muted.','Share game audio',false),
            check('source-audio','Sharing video only','Source audio disconnected.','Change source',true)];
        `);
        assert.deepEqual(result,[true,true],theme);
      }
    });

    await t.test('game follow keeps audio through Custom quality and allows app audio after mute', async () => {
      const state = await run(`
        const s = await make(), from = document.getElementById('from');
        const source = {kind:'window',title:'Launcher'};
        s.active = {channel:5,live:true,nativePending:true,startId:'start',nativeId:'share',source,
          options:{source,preset:'Auto',audioMode:'app',fps:60,bitrate:15,resolution:1440,codec:'av1',maintainFps:true}};
        const changes = [];
        s.change = (active,opts,mode) => { changes.push([mode,opts.audioMode,opts.maintainFps]); active.options=opts; };
        s.nativeStatus({state:'metrics',startId:'start',shareId:'share',sourceChanged:true,
          title:'Game',audioMode:'app',appAudioAvailable:true});
        const quality = s.configure(5,from,'quality');
        s.sheet.querySelector('.share-presets [aria-expanded=false]')?.click();
        s.sheet.querySelector('[data-preset=Custom]').click();
        const motion = [...s.sheet.querySelectorAll('label')].find(l=>l.textContent.includes('Prioritize frame rate')).querySelector('input');
        const visible = [motion.checkVisibility(),s.sheet.querySelector('.share-audio select').checkVisibility()];
        motion.click();
        s.sheet.querySelector('.submit').click();
        await quality;
        const audio = async mode => {
          const result = s.configure(5,from,'audio');
          const choice = s.sheet.querySelector('.share-audio select');
          const before = [choice.value,choice.options[1].disabled];
          choice.value = mode; choice.dispatchEvent(new Event('change'));
          s.sheet.querySelector('.submit').click();
          await result;
          return before;
        };
        const mute = await audio('off'), unmute = await audio('app');
        s.nativeStatus({state:'metrics',startId:'start',shareId:'share',sourceChanged:true,
          audioMode:'off',appAudioAvailable:false});
        const noPid = await audio('off');
        s.active = null; s.close();
        return {visible,mute,unmute,noPid,changes};
      `);
      assert.deepEqual(state,{
        visible:[true,false],mute:['app',false],unmute:['off',false],noPid:['off',true],
        changes:[['quality','app',false],['audio','off',false],['audio','app',false],['audio','off',false]],
      });
    });

    await t.test('a lost app binding explains automatic resume and offers a persistent mute', async () => {
      const state = await run(`
        const s = await make(), from = document.getElementById('from');
        s.active = {channel:5,live:true,nativePending:true,startId:'start',nativeId:'share',
          options:{preset:'Auto',audioMode:'app',fps:60,bitrate:15,resolution:1440,codec:'av1'}};
        const status = detail => s.nativeStatus({state:'metrics',startId:'start',shareId:'share',...detail});
        status({sourceChanged:true,title:'Game',audioMode:'app',appAudioAvailable:true});
        // The helper may emit its status event before the IPC promise
        // resolves. The result must not clear a paused audio binding.
        const bridge=window.__noiseDesktop, update=bridge.updateNativeShare;
        s.bannerParent=()=>document.body;
        bridge.updateNativeShare=async () => {
          const result={audioMode:'off',appAudioPaused:true};
          status(result);
          return {...result,state:'ready'};
        };
        try { await s.change(s.active,{...s.active.options},'audio'); }
        finally { bridge.updateNativeShare=update; }
        let applied;
        s.change = (active,opts) => { applied=opts.audioMode; };
        const pending = s.configure(5,from,'audio');
        const choice = s.sheet.querySelector('.share-audio select');
        const scope = s.sheet.querySelector('.share-audio-detail');
        const before = [choice.value,scope.innerText];
        choice.value='off'; choice.dispatchEvent(new Event('change'));
        const after = scope.innerText;
        s.sheet.querySelector('.submit').click();
        await pending;
        status({audioMode:'off'});
        const paused = s.active.appAudioPaused;
        s.active=null; s.close();
        return {before,after,applied,paused};
      `);
      assert.equal(state.before[0],'app');
      assert.match(state.before[1],/can resume.*Choose Off/);
      assert.match(state.after,/Video only/);
      assert.equal(state.applied,'off');
      assert.equal(state.paused,false);
    });

    await t.test('a live Windows share takes its sound from another app and back, handles never kept', async () => {
      const state = await run(`
        const s = await make(), from = document.getElementById('from');
        const bridge = window.__noiseDesktop, update = bridge.updateNativeShare, open = bridge.openSharePicker;
        const payloads = [], opened = [];
        let reply = {state:'ready',audioMode:'app',audioSource:'custom',audioTitle:'Music'};
        bridge.updateNativeShare = async (p) => { payloads.push(p); return reply; };
        bridge.openSharePicker = async (o) => { opened.push(o ?? null); return 'picker-1'; };
        s.bannerParent = () => document.body;
        const source = {kind:'window',title:'Game'};
        const fresh = () => { s.active = {channel:5,live:true,nativePending:true,startId:'start',nativeId:'share',source,
          options:{source,preset:'Auto',audioMode:'app',fps:60,bitrate:15,resolution:1440,codec:'av1',maintainFps:true}}; };
        const sheet = () => {
          const choice = s.sheet.querySelector('.share-audio select');
          return {values:[...choice.options].map(o=>o.value), value:choice.value,
            frame:!s.sheet.querySelector('.source-frame').hidden, inert:s.sheet.querySelector('.source-frame').inert,
            submit:!s.sheet.querySelector('.submit').hidden && s.sheet.querySelector('.submit').style.visibility !== 'hidden',
            cancel:s.sheet.querySelector('.cancel').style.visibility !== 'hidden',
            armed:new URLSearchParams((s.sheet.querySelector('.source-frame').getAttribute('src') || '#').split('#')[1]).get('armed'),
            apply:!s.sheet.querySelector('.submit').disabled,
            detail:s.sheet.querySelector('.share-audio-detail').innerText};
        };
        const pick = (value) => { const c = s.sheet.querySelector('.share-audio select'); c.value = value; c.dispatchEvent(new Event('change')); };
        const menuLabel = async () => {
          (await import('/streaming.mjs')).sharingMenu(s, from);
          const row = [...s.menu.querySelectorAll('button')].find(b => b.textContent.startsWith('Audio'));
          const text = row.querySelector('small').textContent;
          s.menu.remove();
          return text;
        };
        try {
          fresh();
          s.caps.audioSourceSwitch = true;
          // Another app: the frame's own trusted Apply (the app's confirm) commits.
          let done = s.configure(5,from,'audio');
          for (let i = 0; i < 50 && !s.sheet.querySelector('.source-frame').getAttribute('src'); i++) await new Promise(r => setTimeout(r, 10));
          const before = sheet();
          // This page's Apply never commits Another app.
          pick('custom');
          const custom = sheet();
          s.sheet.querySelector('.submit').click();
          s.sheet.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true}));
          await new Promise(r => setTimeout(r, 30));
          const picked = {open:s.sheet.open, sent:payloads.length};
          dispatchEvent(new CustomEvent('noise-desktop-picker',{detail:{pickerId:'picker-1',action:'confirm'}}));
          await done;
          for (let i = 0; i < 50 && s.active.switching; i++) await new Promise(r => setTimeout(r, 10));
          const pinned = {source:s.active.audioSource, title:s.active.audioTitle,
            kept:'audioSourceHandle' in s.active.options || 'audioSource' in s.active.options, label:await menuLabel()};
          // Back to the shared window: no handle.
          reply = {state:'ready',audioMode:'app'};
          done = s.configure(5,from,'audio');
          const reopened = sheet();
          pick('app');
          s.sheet.querySelector('.submit').click();
          await done;
          for (let i = 0; i < 50 && s.active.switching; i++) await new Promise(r => setTimeout(r, 10));
          const followed = {source:s.active.audioSource, label:await menuLabel()};
          // The pinned app went away: Off with the app's notice.
          s.active.audioSource = 'custom';
          s.nativeStatus({state:'metrics',startId:'start',shareId:'share',audioMode:'off',audioNotice:'App audio unavailable'});
          const lost = {source:s.active.audioSource, mode:s.active.options.audioMode};
          // Older Windows apps: no Another app and no new field.
          s.caps.audioSourceSwitch = false;
          fresh();
          done = s.configure(5,from,'audio');
          const older = sheet();
          pick('off');
          s.sheet.querySelector('.submit').click();
          await done;
          for (let i = 0; i < 50 && s.active.switching; i++) await new Promise(r => setTimeout(r, 10));
          return {before,custom,picked,pinned,reopened,followed,lost,older,opened,
            payloads:payloads.map(p => [p.change,p.audioMode,'audioSourceHandle' in p ? p.audioSourceHandle : 'absent'])};
        } finally {
          bridge.updateNativeShare = update; bridge.openSharePicker = open;
          delete s.caps.audioSourceSwitch; s.sheet?.close(); s.active = null; s.close();
        }
      `);
      assert.deepEqual(state.before.values, ['off','app','custom','system']);
      assert.equal(state.before.value, 'app');
      assert.equal(state.before.frame, true, 'the list keeps its place');
      assert.equal(state.before.inert, true, 'and is unavailable until Another app');
      assert.equal(state.before.submit && state.before.cancel && state.before.apply, true);
      assert.equal(state.before.armed, '0', 'the frame’s Cancel and Apply are unusable');
      assert.equal(state.custom.value, 'custom');
      assert.equal(state.custom.inert, false);
      assert.equal(state.custom.armed, '1');
      assert.equal(state.custom.submit || state.custom.cancel, false, 'the frame owns Cancel and Apply');
      assert.equal(state.custom.apply, false);
      assert.deepEqual(state.picked, {open:true, sent:0}, 'this page cannot commit an app');
      assert.match(state.custom.detail, /only the app you choose/);
      assert.deepEqual(state.pinned, {source:'custom', title:'Music', kept:false, label:'Music only'});
      assert.equal(state.reopened.value, 'custom');
      assert.deepEqual(state.followed, {source:null, label:'Shared app only'});
      assert.deepEqual(state.lost, {source:null, mode:'off'});
      assert.deepEqual(state.older.values, ['off','app','system']);
      assert.deepEqual(state.opened, [{purpose:'audio'},{purpose:'audio'}]);
      assert.deepEqual(state.payloads, [['audio','app','h1'],['audio','app',null],['audio','off','absent']]);
    });

    await t.test('Another app needs an explicit app, keeps focus and offers no Windows picker', async () => {
      const state = await run(`
        const s = await make(), from = document.getElementById('from');
        const bridge = window.__noiseDesktop, saved = {...bridge}, frame = s.caps.pickerFrame;
        const payloads = [];
        const apps = [{id:'a',kind:'window',title:'Music',width:800,height:600},{id:'b',kind:'window',title:'Radio',width:800,height:600},
          {id:'c',kind:'game',title:'Arena',width:1920,height:1080,fps:60}];
        let lists = [apps, apps, apps.filter(a => a.id !== 'b')], listed = 0;
        Object.assign(bridge, {
          updateNativeShare: async (p) => { payloads.push(p); return {state:'ready',audioMode:'app',audioSource:'custom',audioTitle:'Music'}; },
          openSharePicker: async () => 'picker-1',
          listShareSources: async () => ({sources: lists[Math.min(listed++, lists.length - 1)]}),
          selectShareSource: async (_id, sourceId) => 'h-' + sourceId,
        });
        s.bannerParent = () => document.body;
        const source = {kind:'window',title:'Game'};
        s.active = {channel:5,live:true,nativePending:true,startId:'start',nativeId:'share',source,
          options:{source,preset:'Auto',audioMode:'app',fps:60,bitrate:15,resolution:1440,codec:'av1',maintainFps:true}};
        s.caps.audioSourceSwitch = true;
        const wait = ms => new Promise(r => setTimeout(r, ms));
        const view = () => ({pressed:[...s.sheet.querySelectorAll('.capture-source[aria-pressed=true]')].map(b => b.dataset.id),
          cards:[...s.sheet.querySelectorAll('.capture-source')].map(b => b.dataset.id),
          apply:!s.sheet.querySelector('.submit').disabled, windowsPicker:!!s.sheet.querySelector('.system-picker:not([hidden])')
            && s.sheet.querySelector('.system-picker').checkVisibility(),
          focus:document.activeElement?.dataset?.id || ''});
        const pick = (value) => { const c = s.sheet.querySelector('.share-audio select'); c.value = value; c.dispatchEvent(new Event('change')); };
        try {
          // Unframed catalogue.
          s.caps.pickerFrame = '';
          let done = s.configure(5,from,'audio');
          pick('custom');
          for (let i = 0; i < 50 && !s.sheet.querySelector('.capture-source'); i++) await wait(20);
          const first = view();
          s.sheet.querySelector('.submit').click();
          await wait(50);
          const notApplied = payloads.length;
          s.sheet.querySelector('.capture-source[data-id=b]').focus();
          s.sheet.querySelector('.capture-source[data-id=b]').click();
          const chosen = view();
          await wait(3200); // refresh with the same apps keeps the choice
          const kept = view();
          await wait(3200); // Radio quits
          const gone = view();
          s.sheet.querySelector('.submit').click();
          await wait(50);
          const stillNot = payloads.length;
          s.sheet.querySelector('.capture-source[data-id=a]').click();
          s.sheet.querySelector('.submit').click();
          await done;
          for (let i = 0; i < 50 && s.active.switching; i++) await wait(10);
          // Framed: the frame's Windows picker action is ignored for audio.
          s.caps.pickerFrame = frame;
          done = s.configure(5,from,'audio');
          pick('custom');
          dispatchEvent(new CustomEvent('noise-desktop-picker',{detail:{pickerId:'picker-1',action:'system'}}));
          await wait(100);
          const framedSystem = {open:!!s.sheet?.open, windowsPicker:[...s.sheet.querySelectorAll('.system-picker')].some(b => b.checkVisibility()), sent:payloads.length};
          s.sheet.close();
          await done;
          return {first, notApplied, chosen, kept, gone, stillNot, framedSystem,
            payloads:payloads.map(p => [p.change,p.audioMode,p.audioSourceHandle])};
        } finally {
          Object.assign(bridge, saved); s.caps.pickerFrame = frame;
          delete s.caps.audioSourceSwitch; s.sheet?.close(); s.active = null; s.close();
        }
      `);
      assert.deepEqual(state.first.cards, ['a','b','c']);
      assert.deepEqual(state.first.pressed, [], 'no app chosen on first display');
      assert.equal(state.first.apply, false);
      assert.equal(state.first.windowsPicker, false, 'no Windows picker for audio');
      assert.equal(state.notApplied, 0);
      assert.deepEqual(state.chosen.pressed, ['b']);
      assert.equal(state.chosen.apply, true);
      assert.deepEqual(state.kept.pressed, ['b']);
      assert.deepEqual(state.gone.cards, ['a','c']);
      assert.deepEqual(state.gone.pressed, [], 'never another app in place of one that quit');
      assert.equal(state.gone.apply, false);
      assert.equal(state.gone.focus, 'c', 'focus moves to the neighbouring card without choosing it');
      assert.equal(state.stillNot, 0);
      assert.deepEqual(state.framedSystem, {open:true, windowsPicker:false, sent:1});
      assert.deepEqual(state.payloads, [['audio','app','h-a']]);
    });

    await t.test('W91 audio sheet: nothing moves for Another app, Cancel then Apply in the pinned footer', async t => {
      t.after(async () => {
        await browser.send('Emulation.setTouchEmulationEnabled', {enabled:false});
        await browser.send('Emulation.setDeviceMetricsOverride', {width:1280,height:900,deviceScaleFactor:1,mobile:false});
        await run('delete document.body.dataset.layout; delete document.body.dataset.chrome');
      });
      for (const [width, height, touch] of [[820,560,true],[1280,800,false]]) {
        await browser.send('Emulation.setTouchEmulationEnabled', {enabled:touch});
        await browser.send('Emulation.setDeviceMetricsOverride', {width,height,deviceScaleFactor:1,mobile:false});
        for (const framed of [true,false]) {
          const state = await run(`
            if (${touch}) Object.assign(document.body.dataset,{layout:'compact',chrome:'custom'});
            const s = await make(), from = document.getElementById('from'), frame = s.caps.pickerFrame;
            const list = window.__noiseDesktop.listShareSources;
            window.__noiseDesktop.listShareSources = async () => ({sources:[{id:'a',title:'Music',kind:'window',width:800,height:600}]});
            s.caps.audioSourceSwitch = true;
            if (!${framed}) s.caps.pickerFrame = '';
            const source = {kind:'window',title:'Game'};
            s.active = {channel:5,live:true,nativePending:true,startId:'start',nativeId:'share',source,
              options:{source,preset:'Auto',audioMode:'app',fps:60,bitrate:15,resolution:1440,codec:'av1',maintainFps:true}};
            try {
              s.configure(5,from,'audio');
              dispatchEvent(new CustomEvent('noise-desktop-picker',{detail:{pickerId:'picker-1',action:'ready'}}));
              const sheet = s.sheet, q = sel => sheet.querySelector(sel);
              for (let i = 0; i < 50 && !${framed} && !q('.capture-source'); i++) await new Promise(r => setTimeout(r, 20));
              await Promise.all(sheet.getAnimations().map(a => a.finished));
              const rect = e => { const r = e.getBoundingClientRect(); return [Math.round(r.left),Math.round(r.top),Math.round(r.width),Math.round(r.height)]; };
              const measure = () => ({head:rect(q('header')), select:rect(q('.share-audio select')).filter((_, i) => i !== 2), cancel:rect(q('.cancel')), apply:rect(q('.submit')),
                list:rect(q(${framed} ? '.source-frame' : '.source-wrap')), sheet:rect(sheet)});
              const before = measure();
              const choice = q('.share-audio select'); choice.value = 'custom'; choice.dispatchEvent(new Event('change'));
              const after = measure();
              const body = q('.share-body'), foot = q('footer');
              const buttons = [...foot.querySelectorAll('button')].filter(b => !b.hidden).map(b => b.className);
              return {before, after, buttons, scroll:body.scrollHeight - body.clientHeight,
                footer:foot.getBoundingClientRect().bottom <= innerHeight, top:sheet.getBoundingClientRect().top >= 0,
                applyAfterCancel:q('.cancel').compareDocumentPosition(q('.submit')) === Node.DOCUMENT_POSITION_FOLLOWING,
                selectAboveList:q('.share-audio select').getBoundingClientRect().bottom <= q(${framed} ? '.source-frame' : '.source-wrap').getBoundingClientRect().top,
                host:[q('.cancel'), q('.submit')].map(b => getComputedStyle(b).visibility),
                applyEnabled:!q('.submit').disabled, frameInView:${framed} ? q('.source-frame').getBoundingClientRect().bottom <= foot.getBoundingClientRect().top : true};
            } finally {
              window.__noiseDesktop.listShareSources = list; s.caps.pickerFrame = frame;
              delete s.caps.audioSourceSwitch; s.sheet?.close(); s.active = null; s.close();
            }
          `);
          const label = `${width}×${height} ${framed ? 'framed' : 'listed'}`;
          assert.deepEqual(state.after, state.before, label + ': controls keep their positions');
          assert.equal(state.scroll, 0, label);
          assert.ok(state.footer && state.top && state.frameInView, label + JSON.stringify(state));
          assert.ok(state.applyAfterCancel && state.before.apply[0] > state.before.cancel[0], label + ': Cancel first');
          assert.equal(state.before.apply[1], state.before.cancel[1], label + ': Apply beside Cancel, never above');
          assert.ok(state.selectAboveList, label);
          assert.equal(state.applyEnabled, false, label + ': Apply waits for an app');
          assert.deepEqual(state.host, framed ? ['hidden','hidden'] : ['visible','visible'], label + ': framed, the frame owns Cancel and Apply');
        }
      }
    });

    await t.test('failed audio picker open restores host Cancel while keeping Apply disabled for Another app', async () => {
      const state = await run(`
        const s = await make(), from = document.getElementById('from');
        const bridge = window.__noiseDesktop, open = bridge.openSharePicker;
        bridge.openSharePicker = async () => { throw new Error('Native capture is unavailable'); };
        s.caps.audioSourceSwitch = true;
        const source = {kind:'window',title:'Game'};
        s.active = {channel:5,live:true,nativePending:true,startId:'start',nativeId:'share',source,
          audioSource:'custom',audioTitle:'Music',
          options:{source,preset:'Auto',audioMode:'app',fps:60,bitrate:15,resolution:1440,codec:'av1',maintainFps:true}};
        try {
          const done = s.configure(5, from, 'audio');
          await new Promise(r => setTimeout(r, 50));
          const q = sel => s.sheet.querySelector(sel);
          const onCustom = {
            frameHidden: q('.source-frame').hidden,
            statusHidden: q('.frame-status').hidden,
            statusText: q('.frame-status').textContent,
            cancelVisible: getComputedStyle(q('.cancel')).visibility,
            submitVisible: getComputedStyle(q('.submit')).visibility,
            submitDisabled: q('.submit').disabled,
          };
          const choice = q('.share-audio select');
          choice.value = 'off'; choice.dispatchEvent(new Event('change'));
          const onOff = {
            statusHidden: q('.frame-status').hidden,
            cancelVisible: getComputedStyle(q('.cancel')).visibility,
            submitDisabled: q('.submit').disabled,
          };
          choice.value = 'custom'; choice.dispatchEvent(new Event('change'));
          const backCustom = {
            statusHidden: q('.frame-status').hidden,
            cancelVisible: getComputedStyle(q('.cancel')).visibility,
            submitDisabled: q('.submit').disabled,
          };
          q('.cancel').click();
          const closedByCancel = !s.sheet.open;
          await done;
          return {onCustom, onOff, backCustom, closedByCancel};
        } finally {
          bridge.openSharePicker = open;
          delete s.caps.audioSourceSwitch; s.sheet?.close(); s.active = null; s.close();
        }
      `);
      assert.deepEqual(state.onCustom, {
        frameHidden: true, statusHidden: false, statusText: 'Sources unavailable',
        cancelVisible: 'visible', submitVisible: 'visible', submitDisabled: true,
      });
      assert.deepEqual(state.onOff, { statusHidden: true, cancelVisible: 'visible', submitDisabled: false });
      assert.deepEqual(state.backCustom, { statusHidden: false, cancelVisible: 'visible', submitDisabled: true });
      assert.equal(state.closedByCancel, true);
    });

    await t.test('browser tab audio, ended tracks and source changes describe the actual scope', async () => {
      await run(`window.fakeAudio = Object.assign(new EventTarget(),{readyState:'live',enabled:true});
        share.active={channel:5,live:true,codec:'h264',captureNotice:'Native capture failed on the previous attempt.',
          options:{audioMode:'source',preset:'Auto',fps:60,bitrate:18,resolution:1440,codec:'h264'},
          stream:{getAudioTracks:()=>[fakeAudio],getVideoTracks:()=>[{getSettings:()=>({displaySurface:'browser'})}]}};
        share.observeBrowserAudio(share.active, fakeAudio);
        share.configure(5,document.getElementById('from'),'audio');`);
      assert.match(await browser.evaluate("document.querySelector('.share-audio-detail').innerText"), /only the shared tab/);
      await run("fakeAudio.readyState='ended';fakeAudio.dispatchEvent(new Event('ended'))");
      assert.deepEqual(await browser.evaluate("[share.active.options.audioMode,document.querySelector('.share-audio select').value,document.querySelector('.share-audio select').disabled]"),['off','off',true]);
      await run("share.sheet.close()");
      await waitFor('audio sheet removed',"!document.querySelector('.stream-sheet')");
      await run("share.configure(5,document.getElementById('from'),'source')");
      assert.match(await browser.evaluate("share.sheet.querySelector('.share-notices').innerText"),/Browser capture · H264.*Keeps your codec/);
      assert.equal(await browser.evaluate("share.sheet.querySelector('.share-audio select').options[1].disabled"),false);
      await run("share.sheet.close()");
      await waitFor('source sheet removed',"!document.querySelector('.stream-sheet')");
      await run("share.active=null");
    });

    await t.test('App audio stays requested for the Windows picker and its notice shows', async () => {
      await run(`window.result = null; share.configure(5, document.getElementById('from'), 'start').then((o) => { window.result = o; });`);
      await waitFor('sheet again', `!!document.querySelector('.stream-sheet[open]')`);
      assert.equal(await browser.evaluate(`document.querySelector('.share-opts select').value`), 'app');
      // The frame's "Not listed? Use the Windows picker".
      await run(`dispatchEvent(new CustomEvent('noise-desktop-picker', { detail: { pickerId: 'picker-1', action: 'system' } }))`);
      await waitFor('system picker chosen', `!!window.result`);
      assert.deepEqual(await browser.evaluate(`[result.systemPicker, result.audioMode, result.sourceHandle ?? null]`), [true, 'app', null]);
      assert.deepEqual(await browser.evaluate(`(() => { const o = share.nativeOptions(result); return [o.sourceHandle, o.audioMode]; })()`), [null, 'app']);
      // The app answers Off with the notice; the Sharing menu shows it.
      await run(`share.active = { channel: 5, nativePending: true, startId: 's1', nativeId: 'n1', options: { ...result }, settled: { done() {} }, kbps: 15000, fps: 60 };
        share.nativeStatus({ startId: 's1', shareId: 'n1', state: 'ready', audioMode: 'off', audioNotice: 'App audio unavailable for this source' });`);
      assert.equal(await browser.evaluate(`share.active.options.audioMode`), 'off');
      await run(`(await import('/streaming.mjs')).sharingMenu(share, document.getElementById('from'))`);
      assert.match(await browser.evaluate(`document.querySelector('.sharing-menu').textContent`), /Off · App audio unavailable for this source/);
      await run(`share.menu?.remove(); share.active = null;`);
    });

    await t.test('losing a room retires a selection made there after its sheet closed', async () => {
      // A source chosen in room 7's sheet, then the sheet closed with no
      // share: the confirmed selection is still the app's until retired.
      await run(`calls.length = 0; share.configure(7, document.getElementById('from'), 'start');`);
      await waitFor('sheet for room 7', `!!document.querySelector('.stream-sheet[open]')`);
      await run(`dispatchEvent(new CustomEvent('noise-desktop-picker', { detail: { pickerId: 'picker-1', action: 'cancel' } }))`);
      await waitFor('sheet closed', `!document.querySelector('.stream-sheet[open]')`);
      assert.equal(await browser.evaluate(`share.active`), null);
      await run(`share.retainRooms([5, 6])`);
      assert.equal(await browser.evaluate(`calls.filter((c) => c[0] === 'retireShares').length`), 1);
      // Rooms that stay accessible retire nothing more.
      await run(`share.retainRooms([5, 6])`);
      assert.equal(await browser.evaluate(`calls.filter((c) => c[0] === 'retireShares').length`), 1);
      // A selection's room is lost while a share goes on in room 5: only
      // the selections are retired, the share is kept.
      await run(`share.configure(6, document.getElementById('from'), 'start');`);
      await waitFor('sheet for room 6', `!!document.querySelector('.stream-sheet[open]')`);
      await run(`dispatchEvent(new CustomEvent('noise-desktop-picker', { detail: { pickerId: 'picker-1', action: 'cancel' } }))`);
      await waitFor('sheet closed', `!document.querySelector('.stream-sheet[open]')`);
      await run(`share.active = { channel: 5, nativeId: 'n5', options: {}, settled: { done() {} } };`);
      await run(`share.retainRooms([5])`);
      assert.deepEqual(await browser.evaluate(`calls.filter((c) => c[0] === 'retireShares').at(-1)`), ['retireShares', { keepShareId: 'n5' }]);
      assert.equal(await browser.evaluate(`share.active?.nativeId`), 'n5');
      await run(`share.active = null;`);
    });

    await t.test('another server owning capture does not offer a second unusable picker', async () => {
      const state = await run(`
        const s = await make(), bridge = window.__noiseDesktop, open = bridge.openSharePicker;
        bridge.openSharePicker = async () => { throw Error('Inactive server'); };
        try {
          const result = await s.begin(5,document.getElementById('from'));
          return [result,!!s.sheet?.open,!!s.browserRetry,s.error?.text];
        } finally { bridge.openSharePicker = open; s.close(); }
      `);
      assert.deepEqual(state.slice(0,3),[false,false,false]);
      assert.match(state[3],/Another server/);
    });

    await t.test('a pending native start survives unrelated room loss and settles when its page retires', async () => {
      const state = await run(`
        const s = await make(), bridge = window.__noiseDesktop, start = bridge.startNativeShare;
        let rejectStart;
        bridge.startNativeShare = () => new Promise((_,reject)=>{rejectStart=reject;});
        try {
          s.nativeRooms.add(6);
          const starting = s.start(5,{resolution:1440,fps:60,bitrate:15,codec:'av1',audioMode:'off',preset:'Auto'});
          const settled = s.active.settled.promise;
          await new Promise(resolve=>setTimeout(resolve,0));
          const id = s.active.startId;
          s.retainRooms([5]);
          const keep = calls.filter(c=>c[0]==='retireShares').at(-1)[1];
          rejectStart(Error('Document retired'));
          await starting;
          return [!!id && keep?.keepStartId===id,await settled,s.active,s.browserRetry,s.error];
        } finally { bridge.startNativeShare = start; s.close(); }
      `);
      assert.deepEqual(state,[true,false,null,null,null]);
    });

    await t.test('retrying a failed unframed native source switch closes its picker session', async () => {
      await run(`
        const s = await make();
        s.caps = { ...s.caps, pickerFrame: '' };
        s.bannerParent = () => document.body;
        let attempt = 0;
        const origOpen = window.__noiseDesktop.openSharePicker;
        const origUpdate = window.__noiseDesktop.updateNativeShare;
        window.__noiseDesktop.openSharePicker = async () => { calls.push(['openSharePicker', 'retry-picker-1']); return 'retry-picker-1'; };
        window.__noiseDesktop.updateNativeShare = async () => (++attempt === 1 ? { state: 'error' } : { state: 'ready', title: 'Game' });
        s.active = { channel: 5, nativePending: true, nativeId: 'n9', live: true, title: 'Old', options: { preset: 'Auto', resolution: 1440, fps: 60, bitrate: 15, codec: 'auto', audioMode: 'off', cursor: false, maintainFps: true, hdr: false }, settled: { done() {} } };
        await s.change(s.active, { ...s.active.options, source: { id: 'src-1', kind: 'window', title: 'Game' } }, 'source');
        const retry = s.banner.querySelector('button');
        retry.click();
        await new Promise((r) => setTimeout(r, 80));
        window.__noiseDesktop.openSharePicker = origOpen;
        window.__noiseDesktop.updateNativeShare = origUpdate;
        s.close();
      `);
      assert.equal(await browser.evaluate(`calls.filter((c) => c[0] === 'openSharePicker' && c[1] === 'retry-picker-1').length`), 1);
      assert.equal(await browser.evaluate(`calls.filter((c) => c[0] === 'closeSharePicker' && c[1] === 'retry-picker-1').length`), 1);
    });

    await t.test('stopping a browser share while getDisplayMedia is pending stops the captured stream', async () => {
      await run(`
        const s = await make();
        s.bannerParent = () => document.body;
        let stopped = false;
        const fakeTrack = { kind: 'video', readyState: 'live', label: 'Win', stop() { stopped = true; this.readyState = 'ended'; }, applyConstraints: async () => {} };
        const fakeStream = { getVideoTracks: () => [fakeTrack], getAudioTracks: () => [], getTracks: () => [fakeTrack] };
        const origGdm = navigator.mediaDevices?.getDisplayMedia;
        const origMd = navigator.mediaDevices;
        Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: {
          getSupportedConstraints: () => ({}),
          getDisplayMedia: async () => {
            s.active = null;
            return fakeStream;
          },
        } });
        const closedSender = { track: { kind: 'video', readyState: 'ended' }, getParameters() { throw new DOMException('closed', 'InvalidStateError'); } };
        const active = { channel: 5, live: true, title: 'Old', peer: { pc: { getSenders: () => [closedSender] } }, stream: { getAudioTracks: () => [], getTracks: () => [] }, options: { resolution: 1080, fps: 60, bitrate: 10, audioMode: 'off', maintainFps: true } };
        s.active = active;
        await s.changeBrowser(active, active.options, 'source', { cancel: false }, document.createElement('button'));
        Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: origMd });
        window.__browserLeakStopped = stopped;
        s.close();
      `);
      assert.equal(await browser.evaluate(`window.__browserLeakStopped`), true);
    });

    await t.test('a lost room or an in-place sign-out retires the app’s native state', async () => {
      await run(`calls.length = 0; share.configure(5, document.getElementById('from'), 'start');`);
      await waitFor('sheet for room 5', `!!document.querySelector('.stream-sheet[open]')`);
      await run(`share.retainRooms([6])`);
      assert.deepEqual(await browser.evaluate(`calls.filter((c) => c[0] === 'retireShares').length`), 1);
      assert.equal(await browser.evaluate(`!!document.querySelector('.stream-sheet[open]')`), false);
      // Rooms that are still there retire nothing.
      await run(`share.retainRooms([6])`);
      assert.deepEqual(await browser.evaluate(`calls.filter((c) => c[0] === 'retireShares').length`), 1);
      // Sign-out tears the session down in place (app.mjs loginScreen → share.close()).
      await run(`share.store.cancel.abort()`);
      assert.deepEqual(await browser.evaluate(`calls.filter((c) => c[0] === 'retireShares').length`), 2);
    });

    await t.test('Watch prefers each probed native codec, isolates two tiles, and falls back once on failure', async () => {
      const result = await run(`
        const {RoomMedia,Peer} = await import('/room-media.mjs');
        const bridge = window.__noiseDesktop, starts = [], stops = [], layouts = [], browsers = [];
        const all = ['av1','h264','h265','vp8','vp9'];
        const old = Peer.prototype.start;
        const css = document.createElement('link');
        css.rel='stylesheet'; css.href='/room-media.css';
        await new Promise(resolve=>{css.onload=resolve; document.head.append(css)});
        const tiles = document.createElement('div');
        tiles.style.cssText='position:fixed;inset:0;display:grid;grid-template-columns:1fr 1fr';
        document.body.append(tiles);
        const fire = (id,event='frame',frames=1,extra={}) => window.dispatchEvent(new CustomEvent('noise-native-watch',{
          detail:{id,event,frames,width:640,height:360,watchId:129,
            presented:frames-1,elapsedMs:(frames-1)*1000/60,bytes:frames*25000,keys:1,...extra}}));
        Object.assign(bridge,{
          nativeWatchCodecs:async()=>all,
          startNativeWatch:async input=>{starts.push(input);queueMicrotask(()=>fire(input.id));},
          stopNativeWatch:async ({id})=>{stops.push(id);},
          placeNativeWatch:async data=>{layouts.push(data);},
        });
        Peer.prototype.start = async function(entries,connected) {browsers.push(entries.length);connected()};
        const tracks=all.map((codec,i)=>({kind:'video',track:21+i,generation:33+i,codec,member_id:2}));
        const media = Object.assign(Object.create(RoomMedia.prototype),{
          life:new AbortController(),rooms:new Map([[2,{name:'Fixture',members:new Map(),tracks}]]),
          memberId:1,watching:new Map(),nextLegSeq:0,tiles,notice:document.createElement('span'),announcer:document.createElement('span'),
          getNativeCredentials:()=>({pin:'test',session:'test'}),
          store:{},clearEnded(){},redraw(){},bindFocusTile(){},fitStreams(){},
          memberBadge:()=>document.createElement('span'),discard(){},paintSpeaker(){},
          decodeState:async()=>null,report:e=>{throw e}
        });
        try {
          const values = [];
          for (const track of tracks) {
            const ok = await media.watch(2,track);
            const view = [...media.watching.values()].at(-1);
            values.push([ok,view.stats?.codec,view.nativeWatchId,view.peer==null]);
            await new Promise(resolve=>requestAnimationFrame(resolve));
            if (track===tracks[0]) {
              fire(starts[0].id,'frame',61);
              if(view.stats.compositorFps!==60 || view.stats.mbps!==12 || view.stats.keyFrames!==1)
                throw Error('native counter delta incorrect '+JSON.stringify(view.stats));
              for (let n=2; n<=6; n++)
                fire(starts[0].id,'frame',1+n*60,{occluded:true,presented:60});
              if (view.stats.playbackState!=='hidden' || view.stats.compositorFps!==null || !view.native)
                throw Error('occluded presentation counted as a visible stall');
              fire(starts[0].id,'frame',421,{presented:120});
              if (view.stats.compositorFps!==60 || view.stats.playbackState!=='active')
                throw Error('presentation did not recover after occlusion');
              continue;
            }
            const prev = starts.at(-1).id;
            if (track===tracks.at(-1)) {
              fire(prev,'failed'); fire(prev,'failed');
              await new Promise(resolve=>setTimeout(resolve,10));
              if (!view.connected || !view.peer || view.native) throw Error('failed to hand off to browser');
              if (!view.browserFallback || !media.announcer.textContent.includes('browser playback')) throw Error('missing accessible fallback status');
            }
            await media.stopWatch(view.key);
            fire(prev);
          }
          const first = [...media.watching.values()][0];
          if (first.stats.codec!=='AV1') throw Error('a stale event changed the remaining watch');
          await media.stopWatch(first.key);
          // A network failure in one publication must not poison future starts.
          await media.watch(2,tracks.at(-1));
          media.networkOffline = true;
          fire(starts.at(-1).id,'failed');
          if (media.watching.size) throw Error('offline failure stranded a tile');
          media.networkOffline = false;
          media.setNativePlayback(false);
          await media.watch(2,tracks.at(-1));
          await media.stopWatch([...media.watching.keys()][0]);
          return {values,starts:starts.map(s=>[s.track,s.codec,s.generation]),stops:new Set(stops).size,
            browsers,positioned:layouts.some(l=>l.layout?.holes.length>0),remaining:media.watching.size};
        } finally {
          for(const key of media.watching.keys()) await media.stopWatch(key);
          for(const k of ['nativeWatchCodecs','startNativeWatch','stopNativeWatch','placeNativeWatch']) delete bridge[k];
          Peer.prototype.start=old;
          tiles.remove();css.remove();
        }
      `);
      const codecs=['av1','h264','h265','vp8','vp9'];
      assert.deepEqual(result, {values:codecs.map(c=>[true,c.toUpperCase(),129,true]),
        starts:[...codecs.map((c,i)=>[21+i,c,33+i]),[25,'vp9',37]], stops:6,browsers:[1,1],positioned:true,remaining:0});
    });

    await t.test('W31–38 stream switches preserve the other peer, chosen version and keyboard focus', async t => {
      t.after(async () => {
        await browser.send('Emulation.setTouchEmulationEnabled', {enabled:false});
        await browser.send('Emulation.setDeviceMetricsOverride', {width:1280,height:900,deviceScaleFactor:1,mobile:false});
      });
      await browser.send('Emulation.setTouchEmulationEnabled', {enabled:true});
      await browser.send('Emulation.setDeviceMetricsOverride', {width:820,height:560,deviceScaleFactor:1.5,mobile:false});
      const result = await browser.evaluate('(' + testStreamReplacement.toString() + ')()');
      assert.deepEqual(result, { peak:2, other:true, originalStarts:1 });
    });

    await t.test('panelLayout stops clipping above the fullscreen root and restores clipping on exit', async () => {
      const setup = await run(`
        const { panelLayout } = await import('/native-watch.mjs');
        window.__fsPanelLayout = panelLayout;
        const style = document.createElement('style');
        style.id = 'fs-layout-style';
        style.textContent = \`
          #fs-stage { position:fixed; left:345px; top:66px; width:800px; height:700px; overflow:hidden; }
          #fs-figure { position:relative; width:900px; height:760px; margin:0; overflow:hidden; }
          #fs-figure:fullscreen { width:100%; height:100%; }
          #fs-picture { position:relative; width:100%; height:100%; overflow:hidden; }
          #fs-video { position:absolute; inset:0; width:100%; height:100%; display:block; }
          #fs-video:fullscreen { position:fixed; inset:0; width:100%; height:100%; }
          #fs-controls { position:absolute; right:12px; bottom:12px; width:120px; height:28px; }
          #fs-popover { position:fixed; left:20px; top:20px; width:120px; height:80px; margin:0; padding:0; border:0; }
          #fs-bg-toast { position:fixed; left:40px; top:820px; width:200px; height:40px; }
          #fs-other { position:fixed; left:0; top:0; width:100px; height:100px; }
        \`;
        document.head.append(style);
        const stage = document.createElement('div'); stage.id = 'fs-stage';
        const figure = document.createElement('figure'); figure.id = 'fs-figure';
        const picture = document.createElement('div'); picture.id = 'fs-picture';
        const video = document.createElement('video'); video.id = 'fs-video';
        const controls = document.createElement('div'); controls.id = 'fs-controls';
        picture.append(video, controls);
        figure.append(picture);
        stage.append(figure);
        const popover = document.createElement('div'); popover.id = 'fs-popover'; popover.popover = 'auto'; popover.setAttribute('role', 'menu');
        const bgToast = document.createElement('div'); bgToast.id = 'fs-bg-toast'; bgToast.className = 'stream-toast';
        const modal = document.createElement('dialog'); modal.id = 'fs-modal';
        const other = document.createElement('div'); other.id = 'fs-other';
        document.body.append(stage, popover, bgToast, modal, other);
        return {
          before: panelLayout(video),
          stageRect: [stage.getBoundingClientRect().left, stage.getBoundingClientRect().top,
            stage.getBoundingClientRect().right, stage.getBoundingClientRect().bottom],
        };
      `);
      try {
        assert.deepEqual(setup.stageRect, [345, 66, 1145, 766]);
        assert.deepEqual(setup.before.rect, [345, 66, 1245, 826]);
        assert.deepEqual(setup.before.clip, [345, 66, 1145, 766]);

        const inFigureFs = await run(`
          const figure = document.getElementById('fs-figure');
          const picture = document.getElementById('fs-picture');
          const video = document.getElementById('fs-video');
          const popover = document.getElementById('fs-popover');
          const modal = document.getElementById('fs-modal');
          const panelLayout = window.__fsPanelLayout;
          await figure.requestFullscreen();
          await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
          const active = document.fullscreenElement === figure;
          const base = panelLayout(video);
          popover.showPopover();
          const withPopover = panelLayout(video);
          popover.hidePopover();
          modal.showModal();
          const withModal = panelLayout(video);
          modal.close();
          // Child overflow inside the fullscreen root still clips the video.
          picture.style.cssText = 'position:absolute; left:40px; top:30px; width:1000px; height:700px; overflow:hidden;';
          video.style.cssText = 'position:absolute; left:0; top:0; width:1280px; height:900px; display:block;';
          const childClipped = panelLayout(video);
          // The fullscreen root itself still clips a video that overflows it.
          picture.style.cssText = 'position:relative; width:100%; height:100%; overflow:visible;';
          video.style.cssText = 'position:absolute; left:-50px; top:-20px; width:1380px; height:940px; display:block;';
          const rootClipped = panelLayout(video);
          picture.style.cssText = '';
          video.style.cssText = '';
          return { active, base, withPopover, withModal, childClipped, rootClipped };
        `);
        assert.equal(inFigureFs.active, true, 'real figure.requestFullscreen() should enter fullscreen');
        assert.deepEqual(inFigureFs.base.rect, [0, 0, 1280, 900]);
        assert.deepEqual(inFigureFs.base.clip, [0, 0, 1280, 900]);
        assert.deepEqual(inFigureFs.base.holes, [[1148, 860, 1268, 888]]);
        assert.deepEqual(inFigureFs.withPopover.holes, [[1148, 860, 1268, 888], [20, 20, 140, 100]]);
        assert.equal(inFigureFs.withModal, null);
        assert.deepEqual(inFigureFs.childClipped.clip, [40, 30, 1040, 730]);
        assert.deepEqual(inFigureFs.rootClipped.rect, [-50, -20, 1330, 920]);
        assert.deepEqual(inFigureFs.rootClipped.clip, [0, 0, 1280, 900]);

        const afterExit = await run(`
          const video = document.getElementById('fs-video');
          await document.exitFullscreen();
          await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
          return { exited: document.fullscreenElement === null, layout: window.__fsPanelLayout(video) };
        `);
        assert.equal(afterExit.exited, true);
        assert.deepEqual(afterExit.layout.rect, [345, 66, 1245, 826]);
        assert.deepEqual(afterExit.layout.clip, [345, 66, 1145, 766]);

        const videoFs = await run(`
          const video = document.getElementById('fs-video');
          await video.requestFullscreen();
          await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
          const active = document.fullscreenElement === video;
          const layout = window.__fsPanelLayout(video);
          await document.exitFullscreen();
          await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
          return { active, layout };
        `);
        assert.equal(videoFs.active, true, 'real video.requestFullscreen() should enter fullscreen');
        assert.deepEqual(videoFs.layout, { rect: [0, 0, 1280, 900], clip: [0, 0, 1280, 900], holes: [] });

        const unrelatedFs = await run(`
          const other = document.getElementById('fs-other');
          const video = document.getElementById('fs-video');
          await other.requestFullscreen();
          await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
          const active = document.fullscreenElement === other;
          const layout = window.__fsPanelLayout(video);
          await document.exitFullscreen();
          await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
          return { active, layout };
        `);
        assert.equal(unrelatedFs.active, true, 'real other.requestFullscreen() should enter fullscreen');
        assert.equal(unrelatedFs.layout, null);
      } finally {
        await run(`
          if (document.fullscreenElement) await document.exitFullscreen().catch(() => {});
          for (const id of ['fs-layout-style', 'fs-stage', 'fs-popover', 'fs-bg-toast', 'fs-modal', 'fs-other']) {
            document.getElementById(id)?.remove();
          }
          delete window.__fsPanelLayout;
        `);
      }
    });

    await t.test('syncStillPublisher restarts when browser Change source swaps the video track', async () => {
      const changed = await run(`
        const { RoomMedia } = await import('/room-media.mjs');
        const t1 = { kind: 'video', readyState: 'live' };
        const t2 = { kind: 'video', readyState: 'live' };
        let curTrack = t1;
        let stoppedOld = false;
        const fake = {
          memberId: 1,
          store: { host: async () => ({}) },
          rooms: new Map([[5, { preview: { allow_stills: true }, tracks: [{ kind: 'video', rendition_of: null, member_id: 1, track: 9, generation: 2 }] }]]),
          screenShare: { active: { channel: 5, track: 9, stream: { getVideoTracks: () => [curTrack] } } },
          stillPublisher: null,
        };
        RoomMedia.prototype.syncStillPublisher.call(fake);
        const first = fake.stillPublisher;
        const origStop = first.stop;
        first.stop = () => { stoppedOld = true; origStop(); };
        curTrack = t2;
        RoomMedia.prototype.syncStillPublisher.call(fake);
        const second = fake.stillPublisher;
        fake.networkOffline = true;
        RoomMedia.prototype.syncStillPublisher.call(fake);
        const paused = fake.stillPublisher === null;
        fake.networkOffline = false;
        RoomMedia.prototype.syncStillPublisher.call(fake);
        const resumed = fake.stillPublisher?.track === t2 && fake.stillPublisher !== second;
        fake.stillPublisher?.stop();
        return { restarted: second !== first && second?.track === t2, stoppedOld, paused, resumed };
      `);
      assert.deepEqual(changed, { restarted: true, stoppedOld: true, paused: true, resumed: true });
    });

    await t.test('health overview rejects unsafe javascript: update URLs', async () => {
      const hrefs = await run(`
        const { mountHealth } = await import('/health.mjs');
        const root = document.createElement('div');
        document.body.append(root);
        const overview = (url) => ({
          version: '2.0.0', image_ref: 'noise:2.0.0', deployment: 'docker', now_ms: Date.now(), started_at_ms: Date.now() - 60000,
          summary: { state: 'ok', text: 'All checks passed' },
          presence: { online: 1, members: 1, in_voice: 0, live_streams: 0, viewers: 0 },
          video: { current_kbps: 0, peak: null, budget_kbps: null, budget_source: null, history: [] },
          container: { source: null, cpu_percent: null, memory_bytes: null, memory_limit_bytes: null },
          volume: null, storage: { db_bytes: 0, attachments_bytes: 0 },
          checks: [], reachability: { open: [], latest: null, members: [] },
          checkpoint: null, steps: { update: '', recovery: '', stop: '', backup: '', run_from: '', pin: '', set_image: '' },
          update: { newer: true, latest: '2.1.0', url, checked_at_ms: Date.now() },
        });
        const runWith = async (url) => {
          const ac = new AbortController();
          const fakeStore = Object.assign(new EventTarget(), { host: async () => overview(url) });
          mountHealth(root, { store: fakeStore, me: { rank: 'owner' }, signal: ac.signal });
          for (let i = 0; i < 40 && !root.querySelector('.hl-update'); i++) await new Promise((r) => setTimeout(r, 20));
          const href = root.querySelector('[data-key="notes"]')?.getAttribute('href') ?? null;
          ac.abort();
          return href;
        };
        const bad = await runWith('javascript:alert(1)');
        const good = await runWith('https://github.com/jmpijll/noise/releases/tag/v2.1.0');
        root.remove();
        return { bad, good };
      `);
      assert.deepEqual(hrefs, { bad: null, good: 'https://github.com/jmpijll/noise/releases/tag/v2.1.0' });
    });

    await t.test('pwa.mjs offers Reload when a new service worker is already installing on load', async () => {
      const offered = await run(`
        const ws = document.createElement('div');
        ws.className = 'workspace';
        document.body.append(ws);
        const listeners = new Map();
        const installing = {
          state: 'installing',
          addEventListener(type, fn) { (listeners.get(type) || listeners.set(type, []).get(type)).push(fn); },
        };
        const fakeReg = {
          waiting: null, installing, active: { postMessage() {} },
          addEventListener() {}, update: async () => {},
        };
        const prevDesktop = window.__noiseDesktop;
        const prevSw = Object.getOwnPropertyDescriptor(Navigator.prototype, 'serviceWorker');
        window.__noiseDesktop = undefined;
        Object.defineProperty(navigator, 'serviceWorker', { configurable: true, value: {
          controller: { postMessage() {} },
          register: async () => fakeReg,
          addEventListener() {},
          getRegistration: async () => fakeReg,
        } });
        await import('/pwa.mjs?t=' + Date.now());
        await new Promise((r) => setTimeout(r, 30));
        installing.state = 'installed';
        for (const fn of listeners.get('statechange') || []) fn();
        const banner = document.getElementById('update-banner');
        const result = !!banner && !banner.hidden && /new version/.test(banner.textContent);
        banner?.remove();
        ws.remove();
        window.__noiseDesktop = prevDesktop;
        if (prevSw) Object.defineProperty(navigator, 'serviceWorker', prevSw);
        else delete navigator.serviceWorker;
        return result;
      `);
      assert.equal(offered, true);
    });

    await t.test('OS reduced motion and data-motion=off share zero transition duration and immediate geometry', async () => {
      const check = await run(`
        const box = document.createElement('div');
        box.style.cssText = 'position:fixed;left:0;top:0;width:280px;height:40px;transition:width 200ms linear';
        const dlg = document.createElement('dialog');
        document.body.append(box, dlg);
        dlg.showModal();
        const probe = () => {
          box.style.transition = 'none';
          box.style.width = '280px';
          const before = box.offsetWidth;
          box.style.transition = 'width 200ms linear';
          void box.offsetWidth;
          box.style.width = '340px';
          const after = box.offsetWidth;
          const bs = getComputedStyle(box), body = getComputedStyle(document.body), ds = getComputedStyle(dlg);
          return {
            before, after, anims: box.getAnimations().length,
            dur: bs.transitionDuration, delay: bs.transitionDelay,
            fast: body.getPropertyValue('--motion-fast').trim(),
            surface: body.getPropertyValue('--motion-surface').trim(),
            dlgDur: ds.transitionDuration,
          };
        };
        const current = probe();
        const prevMotion = document.documentElement.dataset.motion;
        document.documentElement.dataset.motion = 'off';
        const inAppOff = probe();
        if (prevMotion === undefined) delete document.documentElement.dataset.motion;
        else document.documentElement.dataset.motion = prevMotion;
        dlg.close();
        box.remove();
        dlg.remove();
        return { reduced: matchMedia('(prefers-reduced-motion: reduce)').matches, current, inAppOff };
      `);
      assert.equal(check.reduced, motion === 'reduce');
      assert.equal(check.current.before, 280);
      assert.equal(check.inAppOff.before, 280);
      assert.equal(check.inAppOff.after, 340);
      assert.equal(check.inAppOff.anims, 0);
      assert.equal(check.inAppOff.dur, '0s');
      assert.equal(check.inAppOff.delay, '0s');
      assert.equal(check.inAppOff.dlgDur, '0s');
      assert.equal(check.inAppOff.fast, '0ms');
      assert.equal(check.inAppOff.surface, '0ms');
      if (motion === 'reduce') {
        assert.equal(check.current.after, 340);
        assert.equal(check.current.anims, 0);
        assert.equal(check.current.dur, '0s');
        assert.equal(check.current.delay, '0s');
        assert.equal(check.current.dlgDur, '0s');
        assert.equal(check.current.fast, '0ms');
        assert.equal(check.current.surface, '0ms');
      } else {
        assert.equal(check.current.dur, '0.2s');
        assert.ok(check.current.anims > 0 && check.current.after < 340, JSON.stringify(check.current));
      }
    });

    await t.test('lightbox zoom and overlay placement settle without relying on transition events', async () => {
      await browser.navigate(`http://127.0.0.1:${server.address().port}/client/`);
      await waitFor('app shell ready', `!!document.body?.dataset.layout && !!document.getElementById('image-lightbox')`);
      const svg = `data:image/svg+xml;utf8,${encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="320" height="200"><rect width="320" height="200" fill="#336699"/></svg>')}`;
      const runScenario = async (inAppOff) => run(`
        const { openImageLightbox } = await import('/client/app.mjs');
        const prevMotion = document.documentElement.dataset.motion;
        if (${inAppOff}) document.documentElement.dataset.motion = 'off';
        const dlg = document.getElementById('image-lightbox');
        const stage = document.getElementById('lightbox-stage');
        const img = document.getElementById('lightbox-img');
        const bar = document.getElementById('lightbox-overlay');
        const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches || document.documentElement.dataset.motion === 'off';
        let transitionEnds = 0;
        const onEnd = (e) => { if (e.target === img || e.target === dlg) transitionEnds++; };
        dlg.addEventListener('transitionend', onEnd);
        const waitSettle = async () => {
          if (reduced) {
            await new Promise((r) => requestAnimationFrame(r));
            return;
          }
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const anims = [dlg, img].flatMap((el) => el.getAnimations()).filter((a) => a.playState !== 'finished');
          if (anims.length) {
            await Promise.allSettled(anims.map((a) => a.finished));
            await new Promise((r) => requestAnimationFrame(r));
          }
        };
        const measure = () => {
          const r = bar.getBoundingClientRect(), i = img.getBoundingClientRect(), s = stage.getBoundingClientRect();
          const left = Math.max(i.left, s.left), right = Math.min(i.right, s.right);
          const top = Math.max(i.top, s.top), bottom = Math.min(i.bottom, s.bottom);
          return {
            zoomed: stage.classList.contains('is-zoomed'),
            imgW: Math.round(i.width),
            insideStage: r.left >= s.left - 1 && r.right <= s.right + 1 && r.top >= s.top - 1 && r.bottom <= s.bottom + 1,
            insidePic: r.right <= right + 1 && r.top >= top - 1 && r.bottom <= bottom + 1,
            rightGap: Math.round(right - r.right),
            topGap: Math.round(r.top - top),
          };
        };
        try {
          const loaded = new Promise((resolve) => img.addEventListener('load', resolve, { once: true }));
          openImageLightbox({ src: ${JSON.stringify(svg)}, title: 'Fixture' });
          await loaded;
          await waitSettle();
          const opened = measure();
          dlg.dispatchEvent(new KeyboardEvent('keydown', { key: '+', bubbles: true, cancelable: true }));
          dlg.dispatchEvent(new KeyboardEvent('keydown', { key: '+', bubbles: true, cancelable: true }));
          if (!reduced) await waitSettle();
          const zoomedIn = measure();
          dlg.dispatchEvent(new KeyboardEvent('keydown', { key: '0', bubbles: true, cancelable: true }));
          if (!reduced) await waitSettle();
          const reset = measure();
          return {
            reduced: matchMedia('(prefers-reduced-motion: reduce)').matches,
            inAppOff: document.documentElement.dataset.motion === 'off',
            transitionEnds,
            opened,
            zoomedIn,
            reset,
          };
        } finally {
          dlg.removeEventListener('transitionend', onEnd);
          if (dlg.open) {
            await new Promise((resolve) => {
              dlg.addEventListener('close', resolve, { once: true });
              dlg.close();
            });
          }
          if (prevMotion === undefined) delete document.documentElement.dataset.motion;
          else document.documentElement.dataset.motion = prevMotion;
        }
      `);
      const scenarios = motion === 'reduce' ? [false] : [false, true];
      for (const inAppOff of scenarios) {
        const res = await runScenario(inAppOff);
        for (const [label, m] of [['opened', res.opened], ['zoomedIn', res.zoomedIn], ['reset', res.reset]]) {
          assert.ok(m.insideStage && m.insidePic, `${label} placement: ${JSON.stringify(res)}`);
          assert.ok(m.rightGap >= 6 && m.rightGap <= 10, `${label} rightGap: ${JSON.stringify(res)}`);
          assert.ok(m.topGap >= 6 && m.topGap <= 10, `${label} topGap: ${JSON.stringify(res)}`);
        }
        assert.equal(res.opened.zoomed, false);
        assert.equal(res.zoomedIn.zoomed, true);
        assert.ok(res.zoomedIn.imgW > res.opened.imgW, JSON.stringify(res));
        assert.equal(res.reset.zoomed, false);
        assert.equal(res.reset.imgW, res.opened.imgW);
        if (motion === 'reduce' || inAppOff) {
          assert.equal(res.transitionEnds, 0, `reduced motion must settle without transitionend: ${JSON.stringify(res)}`);
        }
      }
    });

    await t.test('live logs stay quiet during history patches and restore polite announcements for arrivals', async () => {
      const domCheck = await run(`
        const { patchFeed } = await import('/client/app.mjs');
        const checkList = async (id) => {
          const list = document.getElementById(id);
          const events = [];
          const obs = new MutationObserver((records) => {
            for (const r of records) {
              if (r.addedNodes.length) events.push({ live: list.getAttribute('aria-live'), count: r.addedNodes.length });
            }
          });
          obs.observe(list, { childList: true });
          const row = (key, text) => ({
            key, sig: text, content: text,
            build() { const el = document.createElement('div'); el.className = 'post'; el.textContent = text; return el; },
          });
          const history = [row('m:1', 'first'), row('m:2', 'second')];
          patchFeed(list, history, { quiet: true });
          const rightAfter = list.getAttribute('aria-live');
          await new Promise((r) => requestAnimationFrame(r));
          const afterFrame1 = list.getAttribute('aria-live');
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const afterRestore = list.getAttribute('aria-live');
          const historyEvents = events.splice(0);
          patchFeed(list, [...history, row('m:3', 'live arrival')], { quiet: false });
          await Promise.resolve();
          const liveEvents = events.splice(0);
          obs.disconnect();
          list.replaceChildren();
          return { rightAfter, afterFrame1, afterRestore, historyEvents, liveEvents };
        };
        return { feed: await checkList('feed'), thread: await checkList('thread-list') };
      `);
      for (const [name, r] of Object.entries(domCheck)) {
        assert.equal(r.rightAfter, 'off', `${name}: ${JSON.stringify(r)}`);
        assert.equal(r.afterFrame1, 'off', `${name}: ${JSON.stringify(r)}`);
        assert.equal(r.afterRestore, 'polite', `${name}: ${JSON.stringify(r)}`);
        assert.ok(r.historyEvents.length > 0 && r.historyEvents.every((e) => e.live === 'off'), `${name}: ${JSON.stringify(r)}`);
        assert.ok(r.liveEvents.length === 1 && r.liveEvents[0].live === 'polite', `${name}: ${JSON.stringify(r)}`);
      }
      if (motion !== 'no-preference' || !process.env.NOISE_TEST_SERVER_BINARY) return;
      const { startDevUi } = await import('./dev-ui.mjs');
      const dev = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, log: () => {} });
      const liveBrowser = await launchBrowser({ label: 'live-log', disableGpu: true, profileRoot: dev.profiles });
      try {
        await liveBrowser.send('Page.enable');
        await liveBrowser.send('Emulation.setFocusEmulationEnabled', { enabled: true });
        await liveBrowser.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
        await liveBrowser.send('Page.addScriptToEvaluateOnNewDocument', {
          source: `
            window.__logObs = [];
            const attach = () => {
              const obs = new MutationObserver((records) => {
                for (const r of records) {
                  if (r.type === 'childList' && r.addedNodes.length && (r.target.id === 'feed' || r.target.id === 'thread-list')) {
                    const keys = [...r.addedNodes].filter((n) => n.nodeType === 1).map((n) => n.dataset?.key || n.className);
                    if (keys.length) window.__logObs.push({ id: r.target.id, live: r.target.getAttribute('aria-live'), keys });
                  }
                }
              });
              for (const id of ['feed', 'thread-list']) {
                const el = document.getElementById(id);
                if (el) obs.observe(el, { childList: true });
              }
            };
            if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', attach, { once: true });
            else attach();
          `,
        });
        const waitLive = async (what, expr) => {
          for (let i = 0; i < 200; i++) {
            if (await liveBrowser.evaluate(expr).catch(() => false)) return;
            await new Promise((r) => setTimeout(r, 50));
          }
          assert.fail(`${what}: ${expr}`);
        };
        const settleFrames = () => liveBrowser.evaluate('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))))');
        // A later quiet patch can turn the log off again between two looks:
        // wait for polite and take the recorded additions in the same task.
        const takeWhenPolite = (id) => liveBrowser.evaluate(`new Promise((resolve, reject) => {
          const end = performance.now() + 10000, list = document.getElementById('${id}');
          const look = () => {
            const live = list.getAttribute('aria-live');
            if (live === 'polite') resolve({ obs: window.__logObs.splice(0).filter((e) => e.id === '${id}'), live });
            else if (performance.now() > end) reject(Error('${id} stayed aria-live=' + live));
            else setTimeout(look, 20);
          };
          look();
        })`);
        // 1. Cold sign-in
        await liveBrowser.navigate(dev.signInUrl('jamie'));
        await waitLive('sign-in feed', "!document.getElementById('panes').hidden && document.querySelectorAll('#feed .post').length >= 2");
        await settleFrames();
        const signIn = await takeWhenPolite('feed');
        assert.ok(signIn.obs.length > 0 && signIn.obs.every((e) => e.live === 'off'), `sign-in: ${JSON.stringify(signIn)}`);
        assert.equal(signIn.live, 'polite');

        // 2. Channel switch (#general -> #clips)
        const clipsId = typeof dev.channels.clips === 'number' ? dev.channels.clips : dev.channels.clips.channel_id;
        await liveBrowser.evaluate(`document.querySelector('#channels button[data-id="${clipsId}"]').click()`);
        await waitLive('clips history', "document.getElementById('feed').textContent.includes('boss phase at 2:14')");
        await settleFrames();
        const switched = await takeWhenPolite('feed');
        assert.ok(switched.obs.length > 0 && switched.obs.every((e) => e.live === 'off'), `channel switch: ${JSON.stringify(switched)}`);
        assert.equal(switched.live, 'polite');

        // 3. Returning reader reload with 2 missed messages caught up after sign-in (warm cache + server catch-up)
        await liveBrowser.navigate('about:blank');
        await dev.api(dev.members.mara.token, 'history', { op: 'send_message', channel_id: clipsId, client_message_id: 'catchup-1', body: 'missed while reloading 1', upload_ids: [] });
        await dev.api(dev.members.mara.token, 'history', { op: 'send_message', channel_id: clipsId, client_message_id: 'catchup-2', body: 'missed while reloading 2', upload_ids: [] });
        await liveBrowser.navigate(dev.signInUrl('jamie'));
        await waitLive('reloaded panes', "!document.getElementById('panes').hidden && !!document.querySelector('#channels button[data-id=\"" + clipsId + "\"]')");
        await liveBrowser.evaluate(`document.querySelector('#channels button[data-id="${clipsId}"]').click()`);
        await waitLive('catch-up synced', "document.getElementById('feed').textContent.includes('missed while reloading 2')");
        await settleFrames();
        const catchup = await takeWhenPolite('feed');
        assert.ok(catchup.obs.length > 0 && catchup.obs.every((e) => e.live === 'off'), `post-reload catch-up must stay quiet: ${JSON.stringify(catchup)}`);
        assert.equal(catchup.live, 'polite');

        // 4. Genuine live arrival after catch-up
        const liveMsg = (await dev.api(dev.members.mara.token, 'history', { op: 'send_message', channel_id: clipsId, client_message_id: 'live-1', body: 'real live arrival 771', upload_ids: [] })).message;
        await waitLive('live arrival', "document.getElementById('feed').textContent.includes('real live arrival 771')");
        await settleFrames();
        const arrived = await liveBrowser.evaluate("({ obs: window.__logObs.splice(0), live: document.getElementById('feed').getAttribute('aria-live') })");
        assert.ok(arrived.obs.some((e) => e.id === 'feed' && e.live === 'polite'), `live arrival must be polite: ${JSON.stringify(arrived)}`);

        // 5. Thread open (quiet) + live thread reply (polite)
        await dev.api(dev.members.mara.token, 'history', { op: 'send_message', channel_id: clipsId, client_message_id: 'thr-1', thread_root_seq: liveMsg.seq, body: 'existing reply 1', upload_ids: [] });
        await waitLive('thread chip', `!!document.querySelector('#feed .thr[data-root="${liveMsg.seq}"]')`);
        await settleFrames();
        await liveBrowser.evaluate('window.__logObs.splice(0)');
        await liveBrowser.evaluate(`document.querySelector('#feed .thr[data-root="${liveMsg.seq}"]').click()`);
        await waitLive('thread opened', "!document.getElementById('thread-pane').hidden && document.getElementById('thread-list').textContent.includes('existing reply 1')");
        await settleFrames();
        const threadOpen = await takeWhenPolite('thread-list');
        assert.ok(threadOpen.obs.length > 0 && threadOpen.obs.every((e) => e.live === 'off'), `thread open: ${JSON.stringify(threadOpen)}`);
        assert.equal(threadOpen.live, 'polite');

        await dev.api(dev.members.mara.token, 'history', { op: 'send_message', channel_id: clipsId, client_message_id: 'thr-2', thread_root_seq: liveMsg.seq, body: 'live reply 2', upload_ids: [] });
        await waitLive('live thread reply', "document.getElementById('thread-list').textContent.includes('live reply 2')");
        await settleFrames();
        const threadLive = await liveBrowser.evaluate("({ obs: window.__logObs.splice(0).filter((e) => e.id === 'thread-list'), live: document.getElementById('thread-list').getAttribute('aria-live') })");
        assert.ok(threadLive.obs.some((e) => e.live === 'polite'), `live thread reply: ${JSON.stringify(threadLive)}`);
      } finally {
        await liveBrowser.close().catch(() => {});
        await dev.close().catch(() => {});
      }
    });
  } finally {
    await browser.close();
    server.close();
  }
});
