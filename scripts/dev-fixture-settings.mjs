// Noise for Windows ducking bridge. The WP10 section of IMPLEMENTATION.md
// defines session selection, speech and restoration. This fixture models
// the session mixer and uses localStorage in place of native user settings.
export const DUCK_STEPS = [0, 20, 50];

// JavaScript source that installs the fixture as window.__noiseDesktop. Calls
// land in window.__desktopCalls; window.__rejectNextPrefs makes the next
// setPrefs reject (a failing app).
export function desktopBridgeSource({ duckingAvailable = true, duckPercent = 20, pttEnabled = true, pttLabel = 'Mouse 4', version = '1.4.4', legacy = false, nativeShareAvailable = false } = {}) {
  return `(() => {
    const state = { duckingAvailable: ${JSON.stringify(duckingAvailable)}, duckPercent: ${JSON.stringify(duckPercent)}, pttEnabled: ${JSON.stringify(pttEnabled)}, pttLabel: ${JSON.stringify(pttLabel)}, pttVk: 5,
      globalHotkeys: true, trayOnClose: true, launchAtStartup: false, nativeShareAvailable: ${JSON.stringify(nativeShareAvailable)}, version: ${JSON.stringify(version)} };
    const pref = 'fixture.windows.duckPercent';
    const saved = localStorage.getItem(pref);
    if (saved !== null && [0,20,50].includes(Number(saved))) state.duckPercent = Number(saved);
    const sessions = window.__audioSessions = [
      { kind: 'app', base: 0.8 }, { kind: 'noise', base: 1 }, { kind: 'system', base: 0.5 }
    ];
    let speaking = false, endpoint = 'default';
    const mix = () => {
      for (const session of sessions) {
        const eligible = session.kind === 'app' && (session.endpoint || 'default') === endpoint;
        session.volume = session.base * (speaking && eligible ? 1 - (state.duckPercent || 0) / 100 : 1);
      }
    };
    window.__fixtureMixer = {
      add(session) { sessions.push(session); mix(); },
      userVolume(session, value) { session.base = value; mix(); },
      changeEndpoint(value) { endpoint = value; mix(); },
      detach() { speaking = false; mix(); },
    };
    mix();
    let writes = Promise.resolve();
    window.__desktopCalls = [];
    window.__noiseDesktop = {
      getState: async () => { window.__desktopCalls.push(['getState']); return { ...state }; },
      setRemoteSpeech: active => { speaking = active === true; mix(); },
      setPrefs: changes => {
        const commit = writes.then(async () => {
          window.__desktopCalls.push(['setPrefs', changes]);
          if (window.__rejectNextPrefs) { window.__rejectNextPrefs = false; throw new Error('Noise for Windows could not change this.'); }
          if ('duckPercent' in changes) {
            if (!state.duckingAvailable) throw new Error('This version of Noise for Windows cannot lower other apps.');
            if (![0, 20, 50].includes(changes.duckPercent)) throw new Error('duckPercent must be 0, 20 or 50.');
          }
          if ('duckPercent' in changes) localStorage.setItem(pref, String(changes.duckPercent));
          Object.assign(state, changes);
          mix();
          return { ...state };
        });
        writes = commit.catch(() => {});
        return commit;
      },
      capturePttKey: async () => ({ pttVk: 5, pttLabel: 'Mouse 4' }),
      checkUpdates: async () => ({ current: state.version, latest: state.version }),
    };
    if (${JSON.stringify(legacy)}) {
      delete state.duckingAvailable;
      delete state.duckPercent;
      delete window.__noiseDesktop.setRemoteSpeech;
    }
  })();`;
}

// Runs in the page against window.__noiseDesktop; resolves to a list of
// problems (empty when the bridge follows the contract).
export const desktopConformanceSource = `(async () => {
  const problems = [];
  const bridge = window.__noiseDesktop;
  const flat = (s) => (s && typeof s === 'object' ? { ...s, ...(s.prefs && typeof s.prefs === 'object' ? s.prefs : {}) } : {});
  const state = flat(await bridge.getState());
  if (state.duckingAvailable === undefined) return problems;
  if (typeof state.duckingAvailable !== 'boolean') problems.push('getState().duckingAvailable must be a boolean');
  if (![0, 20, 50].includes(state.duckPercent)) problems.push('getState().duckPercent must be 0, 20 or 50');
  if (state.duckingAvailable) {
    if (typeof bridge.setRemoteSpeech !== 'function') return ['missing setRemoteSpeech'];
    const next = state.duckPercent === 50 ? 20 : 50;
    const after = flat(await bridge.setPrefs({ duckPercent: next }));
    if (after.duckPercent !== next) problems.push('setPrefs({ duckPercent }) must answer the new state');
    if (flat(await bridge.getState()).duckPercent !== next) problems.push('getState() must report the value just set');
    const refused = await bridge.setPrefs({ duckPercent: 33 }).then(() => false, () => true);
    if (!refused) problems.push('setPrefs must reject a duckPercent that is not 0, 20 or 50');
    if (flat(await bridge.getState()).duckPercent !== next) problems.push('a refused write mutated state');
    const ordered = await Promise.all([20, 0, 50].map(duckPercent => bridge.setPrefs({duckPercent})));
    if (ordered.map(s => flat(s).duckPercent).join() !== '20,0,50' || flat(await bridge.getState()).duckPercent !== 50)
      problems.push('overlapping writes must commit in invocation order');
    bridge.setRemoteSpeech(true);
    if (window.__fixtureMixer) {
      const alternate = {kind:'app', endpoint:'headphones', base:0.8};
      window.__fixtureMixer.add(alternate);
      window.__fixtureMixer.changeEndpoint('headphones');
      if (alternate.volume !== 0.4 || window.__audioSessions[0].volume !== 0.8) problems.push('continuous speech did not follow the output');
      window.__fixtureMixer.changeEndpoint('default');
      const idx = window.__audioSessions.indexOf(alternate);
      if (idx !== -1) window.__audioSessions.splice(idx, 1);
    }
    bridge.setRemoteSpeech(false);
    await bridge.setPrefs({ duckPercent: state.duckPercent });
  } else {
    const refused = await bridge.setPrefs({ duckPercent: 20 }).then(() => false, () => true);
    if (!refused) problems.push('setPrefs({ duckPercent }) must reject when duckingAvailable is false');
  }
  return problems;
})()`;
