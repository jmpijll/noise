// The Mac host shares only the protected-session methods with Windows.
// In particular, a Mac browser (including Safari) is not a native host.
export const isMacApp = () => typeof globalThis.window?.noiseMac?.request === 'function';
export function isMacBrowser() {
  const nav = globalThis.navigator;
  return !globalThis.window?.__noiseDesktop && !isMacApp() && !(nav?.maxTouchPoints > 1)
    && /mac/i.test(nav?.userAgentData?.platform || nav?.platform || nav?.userAgent || '');
}

// Offer only a published Apple Silicon archive on this server. Don't
// construct release URLs from untrusted manifest fields.
export async function macDownloadURL() {
  if (!isMacBrowser()) return null;
  try {
    const response = await fetch('/download/manifest.json', { cache: 'no-cache', redirect: 'error' });
    const manifest = response.ok && await response.json();
    const file = manifest?.files?.find(f => f.name === 'Noise-macOS-arm64.zip');
    if (file && /^[a-f0-9]{64}$/i.test(file.sha256)) return '/download/' + file.name;
  } catch { /* Optional host downloads. Browser sharing always works. */ }
  return null;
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
    throw Error('Allow Noise in System Settings → Notifications, then try again.');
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
  const supported = /^F\d+$/.test(key) || modifiers.some(m => m && m !== 'shift');
  if (global && (!key || !supported)) {
    throw Error('Use a function key or add Command, Option or Control to use this shortcut in other apps.');
  }
  return { key: supported ? key : '', modifiers: supported ? modifiers : [], global };
}
