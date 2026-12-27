import { spawn, execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { guardProfile, killProfileUsersAsync, removeProfile, sweepProfiles } from './profiles.mjs';

function candidatePaths(kind) {
  const pf = process.env.ProgramFiles || 'C:\\Program Files';
  const pf86 = process.env['ProgramFiles(x86)'] || 'C:\\Program Files (x86)';
  const local = process.env.LOCALAPPDATA || '';
  const winEdge = [
    path.join(pf86, 'Microsoft', 'Edge', 'Application', 'msedge.exe'),
    path.join(pf, 'Microsoft', 'Edge', 'Application', 'msedge.exe'),
  ];
  const winChrome = [
    path.join(pf, 'Google', 'Chrome', 'Application', 'chrome.exe'),
    path.join(pf86, 'Google', 'Chrome', 'Application', 'chrome.exe'),
    local ? path.join(local, 'Google', 'Chrome', 'Application', 'chrome.exe') : '',
    local ? path.join(local, 'Chromium', 'Application', 'chrome.exe') : '',
  ].filter(Boolean);
  const unixChrome = [
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  ];
  const unixEdge = [
    '/usr/bin/microsoft-edge',
    '/usr/bin/microsoft-edge-stable',
    '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
  ];

  const isWin = process.platform === 'win32';
  if (kind === 'edge') return isWin ? winEdge : unixEdge;
  if (kind === 'chrome' || kind === 'chromium') return isWin ? winChrome : unixChrome;
  return isWin ? [...winChrome, ...winEdge] : [...unixChrome, ...unixEdge];
}

export function findBrowser(preferred = 'auto') {
  const norm = String(preferred || 'auto').trim();
  if (norm !== 'auto' && norm !== 'edge' && norm !== 'chrome' && norm !== 'chromium') {
    if (!fs.existsSync(norm)) {
      throw new Error(`Requested browser executable not found: ${norm}`);
    }
    return { name: path.basename(norm), path: norm };
  }
  const candidates = candidatePaths(norm);
  for (const p of candidates) {
    if (p && fs.existsSync(p)) {
      const lower = p.toLowerCase();
      const name = lower.includes('msedge') || lower.includes('edge') ? 'edge' : 'chrome';
      return { name, path: p };
    }
  }
  throw new Error(
    `No Chromium/Edge binary found for "${norm}". Checked: ${candidates.join(', ')}`
  );
}

export function listInstalledBrowsers() {
  const out = [];
  for (const kind of ['chrome', 'edge']) {
    try {
      const found = findBrowser(kind);
      if (!out.some((b) => b.path.toLowerCase() === found.path.toLowerCase())) {
        out.push(found);
      }
    } catch {
      // Not installed
    }
  }
  return out;
}

function forceKillTree(pid) {
  if (!pid) return;
  try {
    if (process.platform === 'win32') {
      execFileSync('taskkill', ['/PID', String(pid), '/T', '/F'], {
        stdio: 'ignore',
        windowsHide: true,
      });
    } else {
      process.kill(pid, 'SIGKILL');
    }
  } catch {
    // Already exited
  }
}

export class CdpBrowser {
  constructor({ label, executablePath, profileDir, proc, ws, targetId, sessionId }) {
    this.label = label;
    this.executablePath = executablePath;
    this.profileDir = profileDir;
    this.proc = proc;
    this.ws = ws;
    this.targetId = targetId;
    this.sessionId = sessionId;
    // Shared with the per-tab copies suites make (Object.create): a counter of
    // their own would reuse ids, and a reply would settle the wrong request.
    this.ids = { next: 1 };
    this.pending = new Map();
    this.consoleLogs = [];
    this.pageErrors = [];
    this.closed = false;

    this.ws.addEventListener('message', (event) => {
      let msg;
      try {
        msg = JSON.parse(typeof event.data === 'string' ? event.data : Buffer.from(event.data).toString('utf8'));
      } catch {
        return;
      }
      if (msg.id && this.pending.has(msg.id)) {
        const entry = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        clearTimeout(entry.timer);
        if (msg.error) {
          entry.reject(new Error(`CDP ${entry.method}: ${msg.error.message} (${msg.error.code})`));
        } else {
          entry.resolve(msg.result);
        }
        return;
      }
      if (msg.method === 'Runtime.consoleAPICalled' && msg.params) {
        const text = (msg.params.args || [])
          .map((a) => (a.value !== undefined ? String(a.value) : a.description || a.type))
          .join(' ');
        this.consoleLogs.push({ type: msg.params.type, text });
      } else if (msg.method === 'Runtime.exceptionThrown' && msg.params) {
        const detail = msg.params.exceptionDetails || {};
        const desc = detail.exception?.description || detail.text || 'Uncaught exception';
        this.pageErrors.push(desc);
      } else if (msg.method === 'Page.javascriptDialogOpening' && msg.params?.type === 'beforeunload') {
        // A page in a call asks before it is left (A28): a test means it.
        this.send('Page.handleJavaScriptDialog', { accept: true }, { sessionId: msg.sessionId }).catch(() => {});
      } else if (msg.method === 'Log.entryAdded' && msg.params?.entry) {
        const e = msg.params.entry;
        if (e.level === 'error' || e.level === 'warning') {
          this.consoleLogs.push({ type: `log:${e.level}`, text: `${e.source}: ${e.text}` });
        }
      }
    });

    this.ws.addEventListener('close', () => {
      for (const [, entry] of this.pending) {
        clearTimeout(entry.timer);
        entry.reject(new Error(`CDP WebSocket closed before ${entry.method} completed`));
      }
      this.pending.clear();
    });
  }

  send(method, params = {}, { sessionId = this.sessionId, timeoutMs = 20000 } = {}) {
    if (this.ws.readyState !== WebSocket.OPEN) {
      return Promise.reject(new Error(`CDP WebSocket not open for ${method}`));
    }
    const id = this.ids.next++;
    const payload = sessionId ? { id, method, params, sessionId } : { id, method, params };
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`CDP timeout after ${timeoutMs}ms calling ${method}`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer, method });
      this.ws.send(JSON.stringify(payload));
    });
  }

  async navigate(url, timeoutMs = 15000) {
    const nav = await this.send('Page.navigate', { url }, { timeoutMs });
    if (nav.errorText) {
      throw new Error(`Navigation to ${url} failed: ${nav.errorText}`);
    }
    // Wait until document.readyState === 'complete' and harness ready. A
    // page that moves on by itself (the dev-ui sign-in link replaces itself
    // with /client/) can be between documents when asked: not ready yet.
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      let ready = false;
      try {
        ready = await this.evaluate('document.readyState === "complete"');
      } catch (e) {
        if (!/navigated or closed|context was destroyed|Cannot find context/.test(e.message)) throw e;
      }
      if (ready) return;
      await new Promise((r) => setTimeout(r, 50));
    }
    throw new Error(`Timed out waiting for ${url} to finish loading`);
  }

  async evaluate(expression, { awaitPromise = true, timeoutMs = 25000 } = {}) {
    const res = await this.send(
      'Runtime.evaluate',
      {
        expression,
        awaitPromise,
        returnByValue: true,
        userGesture: true,
      },
      { timeoutMs }
    );
    if (res.exceptionDetails) {
      const msg =
        res.exceptionDetails.exception?.description ||
        res.exceptionDetails.text ||
        'JS evaluation error';
      throw new Error(`[${this.label}] ${msg}`);
    }
    return res.result ? res.result.value : undefined;
  }

  /**
   * Call a method on `window.__noiseMediaHarness` with JSON-safe arguments.
   * Uses Runtime.callFunctionOn on the global object so arguments are passed cleanly
   * without leaving sensitive tokens in static DOM or logged expressions.
   */
  async callHarness(methodName, ...args) {
    const globalObj = await this.send('Runtime.evaluate', {
      expression: 'window.__noiseMediaHarness',
      returnByValue: false,
    });
    if (!globalObj.result || !globalObj.result.objectId) {
      throw new Error(`[${this.label}] window.__noiseMediaHarness not available`);
    }
    const callRes = await this.send(
      'Runtime.callFunctionOn',
      {
        objectId: globalObj.result.objectId,
        functionDeclaration: `async function(method, argsJson) {
          const args = JSON.parse(argsJson);
          if (typeof this[method] !== 'function') {
            throw new Error('Unknown harness method: ' + method);
          }
          return await this[method](...args);
        }`,
        arguments: [
          { value: methodName },
          { value: JSON.stringify(args) },
        ],
        awaitPromise: true,
        returnByValue: true,
        userGesture: true,
      },
      { timeoutMs: 30000 }
    );
    // Release remote object handle
    try {
      await this.send('Runtime.releaseObject', { objectId: globalObj.result.objectId });
    } catch {
      // ignore
    }
    if (callRes.exceptionDetails) {
      const msg =
        callRes.exceptionDetails.exception?.description ||
        callRes.exceptionDetails.text ||
        `Harness error in ${methodName}`;
      throw new Error(`[${this.label}] ${msg}`);
    }
    return callRes.result ? callRes.result.value : undefined;
  }

  async getVersion() {
    return this.send('Browser.getVersion', {}, { sessionId: null });
  }

  async close() {
    if (this.closed) return { profileRemoved: !fs.existsSync(this.profileDir) };
    this.closed = true;

    // Wait for CDP WebSocket to close after Browser.close — critical for Windows Edge,
    // where the initial launcher PID exits immediately and spawns the real browser process.
    const wsClosed = new Promise((resolve) => {
      if (this.ws.readyState === WebSocket.CLOSED) return resolve();
      this.ws.addEventListener('close', () => resolve(), { once: true });
      setTimeout(resolve, 3500);
    });

    try {
      if (this.ws.readyState === WebSocket.OPEN) {
        await Promise.race([
          this.send('Browser.close', {}, { sessionId: null, timeoutMs: 3000 }),
          new Promise((r) => setTimeout(r, 3000)),
        ]);
      }
    } catch {
      // Proceed to process cleanup
    }

    await wsClosed;

    try {
      this.ws.close();
    } catch {
      // ignore
    }

    if (this.proc && this.proc.exitCode === null) {
      await new Promise((resolve) => {
        let done = false;
        const finish = () => {
          if (!done) {
            done = true;
            resolve();
          }
        };
        this.proc.once('exit', finish);
        setTimeout(() => {
          if (!done) {
            forceKillTree(this.proc.pid);
            setTimeout(finish, 300);
          }
        }, 2500);
      });
    }

    // On Windows the launcher exits first and the browser can hold its profile
    // for most of a minute on a busy machine: keep trying until it lets go.
    let profileRemoved = await removeProfile(this.profileDir, { retries: 100 });
    if (!profileRemoved) {
      // A browser that did not answer Browser.close still holds it.
      await killProfileUsersAsync(this.profileDir);
      profileRemoved = await removeProfile(this.profileDir, { retries: 350 });
    }
    return { profileRemoved };
  }
}

// Leftover profiles are swept once per parent directory and process.
const swept = new Map();

export async function launchBrowser({
  disableGpu = process.env.NOISE_TEST_BROWSER_SOFTWARE === '1',
  adapter = process.env.NOISE_TEST_DXGI_LUID,
  disableVideoDecodeAcceleration = false,
  disableVideoEncodeAcceleration = false,
  label = 'peer',
  browser = 'auto',
  spkiPins = [],
  headless = true,
  autoSelectDesktop = false,
  disableMdnsObfuscation = true,
  startupTimeoutMs = 15000,
  // Parent directory for the throwaway profile; defaults to the system temp dir.
  profileRoot = os.tmpdir(),
} = {}) {
  const found = findBrowser(browser);
  // Use only for an explicitly selected test adapter on a hybrid host.
  // A DXGI LUID is local to this boot. Never change OS graphics policy.
  if (adapter) {
    const [high, low] = adapter.split(',').map(Number);
    if (process.platform !== 'win32' || !headless || disableGpu ||
        !/^-?\d+,\d+$/.test(adapter) || high < -2147483648 ||
        high > 2147483647 || low > 4294967295) {
      throw new Error('NOISE_TEST_DXGI_LUID requires Windows headless GPU mode and decimal HighPart,LowPart');
    }
  }
  if (!swept.has(profileRoot)) swept.set(profileRoot, sweepProfiles(profileRoot));
  await swept.get(profileRoot);
  const suffix = crypto.randomBytes(6).toString('hex');
  const profileDir = path.join(profileRoot, `noise-browser-profile-${label}-${suffix}`);
  fs.mkdirSync(profileDir, { recursive: true });
  guardProfile(profileDir);

  const args = [
    `--user-data-dir=${profileDir}`,
    '--remote-debugging-port=0',
    '--no-first-run',
    '--no-default-browser-check',
    '--disable-background-networking',
    '--disable-sync',
    '--disable-extensions',
    '--disable-component-update',
    '--disable-default-apps',
    '--disable-popup-blocking',
    '--mute-audio',
    '--autoplay-policy=no-user-gesture-required',
    '--use-fake-ui-for-media-stream',
    '--use-fake-device-for-media-stream',
    '--window-size=640,480',
  ];

  if (autoSelectDesktop) args.push('--auto-select-desktop-capture-source=Entire screen');
  if (disableGpu) args.push('--disable-gpu', '--disable-accelerated-video-decode', '--disable-accelerated-video-encode');
  else {
    if (disableVideoDecodeAcceleration) args.push('--disable-accelerated-video-decode');
    if (disableVideoEncodeAcceleration) args.push('--disable-accelerated-video-encode');
  }
  if (headless) {
    args.push('--headless=new');
  }
  if (adapter) args.push('--use-angle=d3d11', `--use-adapter-luid=${adapter}`);
  if (disableMdnsObfuscation) {
    args.push('--disable-features=WebRtcHideLocalIpsWithMdns');
  }
  if (spkiPins.length > 0) {
    args.push(`--ignore-certificate-errors-spki-list=${spkiPins.join(',')}`);
  }
  args.push('about:blank');

  const proc = spawn(found.path, args, {
    stdio: ['ignore', 'ignore', 'pipe'],
    windowsHide: true,
  });

  let stderrBuf = '';
  let wsUrl;
  let session;
  const activePortPath = path.join(profileDir, 'DevToolsActivePort');
  try {
    wsUrl = await new Promise((resolve, reject) => {
      let settled = false;
      let pollTimer = null;
      const cleanupListeners = () => {
        clearTimeout(timer);
        if (pollTimer) clearInterval(pollTimer);
        proc.stderr.off('data', onData);
      };
      const done = (err, value) => {
        if (settled) return;
        settled = true;
        cleanupListeners();
        if (err) reject(err);
        else resolve(value);
      };

      const tryReadActivePort = () => {
        try {
          if (!fs.existsSync(activePortPath)) return null;
          const lines = fs
            .readFileSync(activePortPath, 'utf8')
            .split(/\r?\n/)
            .map((l) => l.trim())
            .filter(Boolean);
          if (lines.length >= 2 && /^\d+$/.test(lines[0]) && lines[1].startsWith('/')) {
            return `ws://127.0.0.1:${lines[0]}${lines[1]}`;
          }
        } catch {
          // File may still be flushing
        }
        return null;
      };

      const timer = setTimeout(() => {
        done(
          new Error(
            `Timed out waiting for ${found.name} CDP endpoint after ${startupTimeoutMs}ms.\nStderr:\n${stderrBuf.slice(-1000)}`
          )
        );
      }, startupTimeoutMs);

      const onData = (chunk) => {
        stderrBuf += chunk.toString('utf8');
        const match = stderrBuf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
        if (match) {
          done(null, match[1]);
        }
      };

      // Poll DevToolsActivePort as well: Windows msedge.exe forks a real browser
      // child, writes DevToolsActivePort, and exits its launcher wrapper with code 0.
      pollTimer = setInterval(() => {
        const fromFile = tryReadActivePort();
        if (fromFile) {
          done(null, fromFile);
        }
      }, 100);

      proc.stderr.on('data', onData);
      proc.once('exit', (code, signal) => {
        if (code !== 0) {
          const fromFile = tryReadActivePort();
          if (fromFile) {
            done(null, fromFile);
          } else {
            done(
              new Error(
                `${found.name} exited before CDP ready (code=${code}, signal=${signal}).\nStderr:\n${stderrBuf.slice(-1000)}`
              )
            );
          }
        }
      });
      proc.once('error', (err) => {
        done(err);
      });
    });

    // On Windows a fresh browser can advertise its port and stall on the
    // first handshake. Reconnect once to the same process, before any page
    // or test commands. Explicit errors and all scenario failures propagate.
    let ws;
    for (let attempt = 1; attempt <= 2; attempt++) {
      const socket = new WebSocket(wsUrl);
      const opened = await new Promise((resolve, reject) => {
        const timer = setTimeout(() => resolve(false), startupTimeoutMs / 2);
        socket.addEventListener('open', () => {
          clearTimeout(timer);
          resolve(true);
        }, { once: true });
        socket.addEventListener('error', (ev) => {
          clearTimeout(timer);
          reject(new Error(`CDP WebSocket error: ${ev.message || 'connection failed'}`));
        }, { once: true });
      });
      if (opened) {
        ws = socket;
        break;
      }
      socket.close();
      if (attempt === 1) console.warn('CDP handshake stalled before page setup. Reconnecting once.');
    }
    if (!ws) throw new Error(`CDP WebSocket open timeout after ${startupTimeoutMs}ms`);

    session = new CdpBrowser({
      label,
      executablePath: found.path,
      profileDir,
      proc,
      ws,
      targetId: null,
      sessionId: null,
    });

    // Create a clean page target and attach flattened CDP session.
    const { targetId } = await session.send(
      'Target.createTarget',
      { url: 'about:blank' },
      { sessionId: null }
    );
    const { sessionId } = await session.send(
      'Target.attachToTarget',
      { targetId, flatten: true },
      { sessionId: null }
    );
    session.targetId = targetId;
    session.sessionId = sessionId;

    await session.send('Page.enable');
    await session.send('Runtime.enable');
    await session.send('Log.enable');

    if (adapter) {
      const { gpu } = await session.send('SystemInfo.getInfo', {}, { sessionId: null });
      const { gpu_compositing, video_decode } = gpu.featureStatus;
      console.error(`[graphics ${label}] ${gpu.auxAttributes.glRenderer}, compositor=${gpu_compositing}, decode=${video_decode}`);
      if (gpu_compositing !== 'enabled') {
        throw new Error('Requested hardware compositor unavailable');
      }
    }

    return session;
  } catch (err) {
    if (session) {
      await session.close();
    } else {
      if (proc.exitCode === null) forceKillTree(proc.pid);
      await removeProfile(profileDir);
    }
    throw err;
  }
}
