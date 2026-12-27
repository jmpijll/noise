// The Mac host shares protected-session and Noise ID methods with Windows.
// In particular, a Mac browser (including Safari) is not a native host.
export const isMacApp = () => typeof globalThis.window?.noiseMac?.request === 'function';
// design: native. Ask what the device is or can do, never how wide the window is.
const platform = () => { const nav = globalThis.navigator; return nav?.userAgentData?.platform || nav?.platform || ''; };
export const isWindowsApp = () => !!globalThis.window?.__noiseDesktop && !isMacApp();
export const isWindowsBrowser = () => !globalThis.window?.__noiseDesktop && !isMacApp() && /^win/i.test(platform());
export const isMobileDevice = () => /Android|iPhone|iPad|iPod/i.test(globalThis.navigator?.userAgent || '')
  || (globalThis.navigator?.platform === 'MacIntel' && globalThis.navigator.maxTouchPoints > 1);
// Every app shares natively; a browser needs the capture API (no phone or tablet has it).
export const canShareScreen = () => isMacApp() || isWindowsApp()
  || !!(globalThis.navigator?.mediaDevices?.getDisplayMedia && globalThis.RTCPeerConnection);
export const thisDevice = () => isMacApp() ? 'on this Mac' : isWindowsApp() ? 'on this PC' : 'in this browser';
// The call is on another open server: the app hands this key to its page.
// `key`: { action: 'toggle-mute' | 'toggle-deafen' } or { ptt }.
export function sendVoiceKey(key) {
  if (document.body.dataset.voiceElsewhere !== 'true') return false;
  const mac = window.noiseMac, desktop = window.__noiseDesktop;
  if (mac) {
    if (!mac.features?.includes?.('voiceKey')) return false;
    mac.request('voiceKey', key).catch(() => {});
  } else if (desktop?.voiceKey) desktop.voiceKey(key);
  else return false;
  return true;
}
// Who refused the microphone, and where to allow it.
export const micRefused = () => isMacApp() || isWindowsApp() ? 'Noise can’t use your microphone' : 'The browser blocked your microphone';
export const micRemedy = () => isMacApp() ? 'Allow Noise in System Settings › Privacy & Security › Microphone, then try again.'
  : isWindowsApp() ? 'Allow microphone access for desktop apps in Windows Settings › Privacy & security › Microphone, then try again.'
    : 'Allow microphone access in your browser’s site permissions, then try again.';
export function isMacBrowser() {
  const nav = globalThis.navigator;
  return !globalThis.window?.__noiseDesktop && !isMacApp() && !(nav?.maxTouchPoints > 1)
    && /mac/i.test(nav?.userAgentData?.platform || nav?.platform || nav?.userAgent || '');
}

// This server's own Apple Silicon archive when it publishes one, else the
// matching GitHub release, as for Windows. Don't construct release URLs
// from untrusted manifest fields.
export const MAC_RELEASE = 'https://github.com/jmpijll/noise/releases/download/v2.4.0-rc.1/Noise-macOS-arm64.zip';
export async function macDownloadURL() {
  if (!isMacBrowser()) return null;
  try {
    const response = await fetch('/download/manifest.json', { cache: 'no-cache', redirect: 'error' });
    const manifest = response.ok && await response.json();
    const file = manifest?.files?.find(f => f.name === 'Noise-macOS-arm64.zip');
    if (file && /^[a-f0-9]{64}$/i.test(file.sha256)) return '/download/' + file.name;
  } catch { /* Optional host downloads. */ }
  return MAC_RELEASE;
}

// This non-secret hint lets a Keychain outage lead with the password
// field. It is never authentication and cannot unlock a workspace.
const hintKey = 'noise.mac.account.v1';
export function macAccountHint() {
  try {
    const hint = JSON.parse(localStorage.getItem(hintKey));
    if (typeof hint?.username === 'string' && hint.username && /^[a-f0-9]{64}$/i.test(hint.pin)) return hint;
  } catch {}
  return null;
}
export function setMacAccountHint({ username, pin } = {}) {
  try {
    if (username && pin) localStorage.setItem(hintKey, JSON.stringify({ username, pin }));
    else localStorage.removeItem(hintKey);
  } catch {}
}

// Notification permission is app-wide. Only an explicit Enable or
// Settings toggle can reach the system permission request.
export async function setMacNotifications(enabled) {
  if (!enabled) {
    await window.noiseMac.request('notificationsOff');
  } else if (await window.noiseMac.request('requestNotifications') !== true) {
    throw Error('Allow Noise in System Settings › Notifications, then try again.');
  }
  window.dispatchEvent(new CustomEvent('noise:desktop-notifications', { detail: { on: enabled } }));
  return enabled;
}

// Use physical keyboard codes for the native shortcut. The focused
// shortcut always goes through Noise's regular key and microphone gates.
export function macHotkey(combo, global, code) {
  const keys = combo.split('+');
  const name = keys.pop();
  const key = code || (/^[A-Z]$/.test(name) ? 'Key' + name : /^\d$/.test(name) ? 'Digit' + name : name);
  const mods = { Mod: 'command', Ctrl: 'control', Alt: 'option', Shift: 'shift' };
  const modifiers = keys.map(k => mods[k]);
  const supported = /^F(?:[1-9]|1\d|20)$/.test(key) || modifiers.some(m => m && m !== 'shift');
  if (global && (!key || !supported)) {
    throw Error('Use a function key or add Command, Option or Control to use this shortcut in other apps.');
  }
  return { key: supported ? key : '', modifiers: supported ? modifiers : [], global };
}
