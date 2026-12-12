// Helpers shared by the browser suites: polling, selector quoting, the DOM
// click and the busy-host retry. Each suite binds its own poller once:
//   const { until, waitFor } = poller(<poll interval in ms>[, <default timeout>]);
export const wait = (ms) => new Promise((r) => setTimeout(r, ms));
export const q = (s) => 'document.querySelector(' + JSON.stringify(s) + ')';

// `until(label, fn, ms)` polls fn every `interval` ms until it returns a
// truthy value; after `ms` (the suite's default when omitted) it throws naming
// the label and the last error. `waitFor` polls a page expression instead.
export const poller = (interval, defaultMs = 20000) => {
  async function until(label, fn, ms = defaultMs) {
    const end = Date.now() + ms;
    let last;
    while (Date.now() < end) {
      try { if (await fn()) return; } catch (e) { last = e; }
      await wait(interval);
    }
    throw Error('Timed out waiting for ' + label + (last ? ' (' + last.message + ')' : ''));
  }
  const waitFor = (b, label, js, ms) => until(label, () => b.evaluate(js), ms);
  return { until, waitFor };
};
export const click = (b, sel) => b.evaluate(`(() => { const el = ${q(sel)}; if (!el) throw Error('missing ' + ${JSON.stringify(sel)}); el.click(); })()`);

// A direct host call from a test retries a busy host (four database slots):
// at most eight attempts, 300 ms linear backoff, any other error at once.
export const retryingApi = (h) => async (...args) => {
  for (let attempt = 1; ; attempt++) {
    try { return await h.api(...args); }
    catch (e) { if (!/server_busy/.test(e.message) || attempt >= 8) throw e; await wait(300 * attempt); }
  }
};
