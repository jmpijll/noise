// design: notify, permission, session. One controller per signed-in page.
// No page UI or permission prompt on import, startup, focus or subscription change.
import { isMacApp, isMobileDevice, isWindowsApp } from './mac-settings.mjs';

export function supportsPhonePush() {
  const nav = globalThis.navigator;
  return !!(globalThis.isSecureContext && isMobileDevice() && !isMacApp() && !isWindowsApp()
    && (/Android/i.test(nav.userAgent) || nav.standalone || globalThis.matchMedia?.('(display-mode: standalone)').matches)
    && nav.serviceWorker && nav.locks && globalThis.PushManager && globalThis.Notification?.requestPermission
    && globalThis.ServiceWorkerRegistration?.prototype.showNotification);
}

function bytes(value) {
  return Uint8Array.from(atob(value.replaceAll('-', '+').replaceAll('_', '/')), c => c.charCodeAt(0));
}
function encoded(value) {
  return btoa(String.fromCharCode(...new Uint8Array(value))).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
}
async function fingerprint(sub) {
  const data = new TextEncoder().encode(JSON.stringify(sub.toJSON()));
  return encoded(await crypto.subtle.digest('SHA-256', data));
}
function limited(promise, ms = 5000) {
  let timer;
  const fail = new Promise((_, reject) => { timer = setTimeout(() => reject(Error('push_unavailable')), ms); });
  return Promise.race([promise, fail]).finally(() => clearTimeout(timer));
}
// A long poll, an open window or a running call alone never counts as
// attention. Report actual input at most once per 10 s and release on blur.
function attention(store, signal) {
  const page = crypto.randomUUID();
  let until = 0;
  let sending = Promise.resolve();
  function report(active) {
    sending = sending.then(() => {
      if (!signal.aborted) return store.host('push', { op: 'activity', page, active }, { signal });
    }).catch(() => {});
  }
  const input = e => {
    if (!e.isTrusted || document.hidden || !document.hasFocus() || Date.now() < until) return;
    until = Date.now() + 10_000;
    report(true);
  };
  const away = () => {
    if (until) report(false);
    until = 0;
  };
  for (const event of ['pointerdown', 'keydown', 'wheel', 'touchstart']) {
    window.addEventListener(event, input, { capture: true, passive: true, signal });
  }
  window.addEventListener('blur', away, { signal });
  window.addEventListener('pagehide', away, { signal });
  document.addEventListener('visibilitychange', () => { if (document.hidden) away(); }, { signal });
}

export function phonePush(store) {
  const life = new AbortController();
  const { signal } = life;
  const supported = supportsPhonePush();
  const sw = supported ? navigator.serviceWorker : null;
  let enabled = false, offered = false, prepared = null, busy = null;
  const live = () => {
    if (signal.aborted) throw Error('push_session_ended');
  };
  const call = (op, fields = {}) => {
    live();
    return store.host('push', { op, ...fields }, { signal });
  };
  const status = () => ({ supported: offered, enabled, permission: supported ? Notification.permission : null });
  const change = operation => navigator.locks.request('noise-phone-push', { signal }, operation);
  const subscribe = ({ reg, key }) => reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: bytes(key) });

  async function register(ready, sub) {
    const { reg, key, previous } = ready;
    let { saved } = ready;
    const data = sub.toJSON();
    const id = await fingerprint(sub);
    const current = await store.phonePushRecord();
    if (current.revision !== saved.revision) {
      // Enable starts before the lock. Off may already have looked for this
      // address, or a concurrent Enable may have adopted the same one.
      if (!current.binding || current.fingerprint !== id) await sub.unsubscribe();
      throw Error('push_changed');
    }
    let binding;
    try {
      // Save the first consent handle before sending it. A retry (even
      // with another endpoint) can find this installation after a lost reply.
      if (!saved.binding) {
        const enrollment = encoded(crypto.getRandomValues(new Uint8Array(32)));
        saved = ready.saved = await store.phonePushRecord({ binding: enrollment }, saved.revision);
      }
      ({ binding } = await call('subscribe', {
        endpoint: data.endpoint, p256dh: data.keys.p256dh, auth: data.keys.auth, public_key: key, previous,
        enrollment: previous ? undefined : saved.binding,
      }));
      live();
      const next = await store.phonePushRecord({ binding, fingerprint: id }, saved.revision);
      live();
      prepared = { reg, key, saved: next, previous: binding };
      enabled = true;
      return status();
    } catch (error) {
      if (binding) {
        // A stopped controller or failed write is not withdrawal. Only
        // remove an accepted handle when its local owner really changed.
        const retired = await store.phonePushRecord().then(
          owner => owner.binding !== binding,
          failure => failure.message === 'push_session_ended' || failure.message === 'signed out',
        );
        if (!retired) throw error;
        await store.host('push', { op: 'unsubscribe', binding }).catch(() => {});
      }
      await sub.unsubscribe().catch(() => {});
      if (error.message === 'invalid_input:push_unsupported') throw Error('push_unsupported');
      throw error;
    }
  }

  async function inspect(renew) {
    if (!supported) return status();
    const reg = await limited(sw.ready);
    if (!reg.active || !reg.pushManager || reg.scope !== new URL('/client/', location.origin).href) throw Error('push_unavailable');
    const before = await store.phonePushRecord();
    // Never hold the installation lock during a slow startup or offline read.
    const server = await call('state', { binding: before.binding ?? null });
    live();
    return change(async () => {
      let saved = await store.phonePushRecord();
      if (saved.revision !== before.revision) throw Error('push_changed');
      const key = server.public_key;
      const previous = server.consent ? saved.binding : null;
      offered = !!key;
      let sub = await reg.pushManager.getSubscription();
      const appKey = sub?.options?.applicationServerKey;
      const same = !!(sub && previous && saved.fingerprint === await fingerprint(sub));
      const matches = appKey ? encoded(appKey) === key : same && server.current;
      enabled = !!(same && matches && server.current && Notification.permission === 'granted');
      // Remove orphaned addresses in preparation for a possible tap. On
      // 410, keep a browser replacement that already rotated under this key.
      if (!previous && saved.fingerprint) saved = await store.phonePushRecord(null, saved.revision);
      if (sub && (!previous || (key && (!matches || (same && !server.registered))))) {
        await store.clearPhoneSubscription(reg);
        sub = null;
      }
      live();
      prepared = { reg, key, previous, saved };
      if (!renew || !previous || !key || enabled || Notification.permission !== 'granted') return status();
      return register(prepared, sub ?? await subscribe(prepared));
    });
  }

  async function disable() {
    enabled = false;
    const known = prepared;
    // Stop handling taps immediately. Retain the prepared worker and key
    // through partial cleanup so a successful Retry can enable again.
    prepared = known && { ...known, previous: null };
    let saved, failure;
    try {
      saved = await store.phonePushRecord();
      const cleared = await store.phonePushRecord(null, saved.revision);
      if (prepared) prepared.saved = cleared;
    } catch (error) {
      if (error.message === 'push_session_ended') throw error;
      failure = error;
    }
    // Each side can be missing or unreachable independently. The server
    // can still remove this login's rows if local storage lost the binding.
    const binding = (saved ?? known?.saved)?.binding ?? null;
    const results = await Promise.allSettled([
      store.clearPhoneSubscription(known?.reg),
      call('unsubscribe', { binding }),
    ]);
    if (failure) throw failure;
    for (const result of results) if (result.status === 'rejected') throw result.reason;
    return status();
  }

  function run(action) {
    // Off takes the next mutation slot immediately, even when a previous
    // startup read has no answer. The saved revision invalidates that read.
    const wait = action === 'off' ? null : busy;
    const operation = (wait ?? Promise.resolve()).catch(() => {}).then(() => {
      live();
      if (action === 'off') return change(disable);
      return inspect(action === 'renew');
    });
    busy = operation;
    return operation.finally(() => { if (busy === operation) busy = null; });
  }

  async function on() {
    live();
    if (!offered || enabled || Notification.permission === 'denied') return status();
    const ready = prepared;
    if (!ready?.key || busy) throw Error('push_unavailable');
    // subscribe() itself requests permission. It must start in this exact
    // tap, before any worker, permission, storage, lock or server await.
    let pending;
    try { pending = subscribe(ready); } catch (error) { pending = Promise.reject(error); }
    const result = pending.then(sub => ({ sub }), error => ({ error }));
    const operation = change(async () => {
      const { sub, error } = await result;
      if (error) {
        if (error.name === 'NotAllowedError' || Notification.permission !== 'granted') return status();
        throw error;
      }
      live();
      return register(ready, sub);
    });
    busy = operation;
    try { return await operation; }
    finally { if (busy === operation) busy = null; }
  }

  const renew = () => run('renew');
  const refresh = () => { if (!busy && !document.hidden) renew().catch(() => {}); };
  // The page and worker serialize sound decisions on the same owner record.
  // Only a cue that actually started can silence a later system alert.
  async function messageCue(channel, seq, play) {
    if (!enabled || !Number.isSafeInteger(seq) || seq <= 0) return play();
    const key = channel + ':' + seq;
    let handled = false;
    try {
      await store.phonePushRecord({ cue(recent) {
        handled = true;
        if (!signal.aborted && !recent.includes(key) && play()) return [...recent.slice(-255), key];
      } }, prepared.saved.revision);
    } catch (error) {
      if (!handled && !signal.aborted && error.message !== 'push_session_ended' && error.message !== 'signed out') play();
    }
  }
  function dispose() {
    life.abort();
    enabled = false;
    prepared = null;
  }
  attention(store, signal);
  window.addEventListener('noise:session-cleared', dispose, { signal });
  if (supported) {
    window.addEventListener('focus', refresh, { signal });
    window.addEventListener('online', refresh, { signal });
    document.addEventListener('visibilitychange', refresh, { signal });
    sw.addEventListener('message', ({ data, source, ports }) => {
      if (data?.type === 'noise-push-changed') refresh();
      if (source !== prepared?.reg.active || !prepared?.previous) return;
      if (data?.type === 'noise-push-match') ports[0]?.postMessage(prepared.previous);
      if (data?.type === 'noise-push-open' && data.binding === prepared.previous
        && Number.isSafeInteger(data.channel) && data.channel > 0) location.hash = '#c=' + data.channel;
    }, { signal });
  }
  return { state: () => run('state'), on, off: () => run('off'), renew, messageCue, dispose };
}
