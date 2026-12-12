// The Windows app's local preview of the user's own share (WP8), served by
// the app on its own origin and shown as a frame in the host page's sender
// tile. Preview pictures come only to this document, never to the host page.
'use strict';
(() => {
  const webview = window.chrome && window.chrome.webview;
  const image = document.querySelector('img');
  const MAX_JPEG_CHARS = 360000;
  let url = '', shown = false, tries = 0, decoding = false, pending = '';
  let lastVisible = null, helloTimer = 0;

  function isVisible() {
    return !document.hidden && window.innerWidth > 0 && window.innerHeight > 0;
  }

  function scheduleHello() {
    if (shown || helloTimer) return;
    helloTimer = setTimeout(() => {
      helloTimer = 0;
      hello();
    }, 2000);
  }

  function reportVisibility(force = false) {
    const visible = isVisible();
    if (!force && visible === lastVisible) return;
    lastVisible = visible;
    webview.postMessage({ op: 'visible', visible });
    if (visible && !shown) {
      tries = 0;
      hello();
    }
  }

  function hello() {
    if (shown || tries++ > 20) return;
    const visible = isVisible();
    lastVisible = visible;
    webview.postMessage({ op: 'hello', visible });
    scheduleHello();
  }

  function base64ToBlob(b64) {
    const bin = atob(b64);
    const len = bin.length;
    const bytes = new Uint8Array(len);
    for (let i = 0; i < len; i++) bytes[i] = bin.charCodeAt(i);
    return new Blob([bytes], { type: 'image/jpeg' });
  }

  function show(b64) {
    if (decoding) {
      pending = b64;
      return;
    }
    decoding = true;
    let next = '';
    try {
      next = URL.createObjectURL(base64ToBlob(b64));
    } catch {
      decoding = false;
      return;
    }
    const done = () => {
      if (url && url !== next) URL.revokeObjectURL(url);
      url = next;
      shown = true;
      decoding = false;
      if (pending) {
        const queued = pending;
        pending = '';
        show(queued);
      }
    };
    image.src = next;
    if (typeof image.decode === 'function') {
      image.decode().then(done, done);
    } else {
      done();
    }
  }

  if (!webview) return;
  webview.addEventListener('message', (event) => {
    const m = event.data;
    if (!m || m.op !== 'picture' || typeof m.jpeg !== 'string' || m.jpeg.length > MAX_JPEG_CHARS || !m.jpeg.startsWith('/9j/')) return;
    show(m.jpeg);
  });
  document.addEventListener('visibilitychange', () => reportVisibility());
  window.addEventListener('resize', () => reportVisibility());
  window.addEventListener('pageshow', () => reportVisibility());
  window.addEventListener('pagehide', () => {
    if (lastVisible !== false) {
      lastVisible = false;
      webview.postMessage({ op: 'visible', visible: false });
    }
  });
  if (typeof ResizeObserver === 'function') {
    new ResizeObserver(() => reportVisibility()).observe(document.documentElement);
  }
  hello();
})();
