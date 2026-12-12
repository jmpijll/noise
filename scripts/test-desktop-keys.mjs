// Noise for Windows: the global mute, deafen and push to talk keys while
// Noise itself has focus (rc.3 F-02, src/browser/shortcuts.mjs). The app's
// hook does not see keys the WebView2 takes there, so the page acts on them;
// when both the page and the hook see one press, only the first acts.
// Pure functions only.
//
//   node --test scripts/test-desktop-keys.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';

globalThis.localStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} };
const { createDesktopDedupe, DESKTOP_DEDUPE_MS, desktopToggleFor, isDesktopPttKey } = await import('../src/browser/shortcuts.mjs');

const clock = () => {
  let t = 1000;
  return { now: () => t, advance: (ms) => { t += ms; } };
};

test('one press seen by the page and the hook toggles once, in either order', () => {
  const c = clock();
  const d = createDesktopDedupe(c.now);
  // The page first (the hook fired too, its event came later).
  assert.equal(d.take('mute', 'page'), true);
  c.advance(40);
  assert.equal(d.take('toggle-mute', 'desktop'), false, 'the hook event of the same press');
  // The hook first.
  c.advance(2000);
  assert.equal(d.take('toggle-deafen', 'desktop'), true);
  c.advance(10);
  assert.equal(d.take('deafen', 'page'), false, 'the page keydown of the same press');
});

test('only the hook (Noise in the background) or only the page (Noise in front) toggles every press', () => {
  const c = clock();
  const d = createDesktopDedupe(c.now);
  for (let i = 0; i < 3; i++) {
    assert.equal(d.take('toggle-mute', 'desktop'), true);
    c.advance(100);
  }
  for (let i = 0; i < 3; i++) {
    c.advance(DESKTOP_DEDUPE_MS);
    assert.equal(d.take('mute', 'page'), true);
    c.advance(100);
  }
});

test('a second press after the window, or of the other action, is its own toggle', () => {
  const c = clock();
  const d = createDesktopDedupe(c.now);
  assert.equal(d.take('mute', 'page'), true);
  c.advance(10);
  assert.equal(d.take('toggle-deafen', 'desktop'), true, 'deafen is not mute');
  c.advance(DESKTOP_DEDUPE_MS);
  assert.equal(d.take('toggle-mute', 'desktop'), true, 'outside the window');
  // A pair is consumed once: a third report within the window acts.
  const e = createDesktopDedupe(c.now);
  assert.equal(e.take('mute', 'page'), true);
  assert.equal(e.take('toggle-mute', 'desktop'), false);
  assert.equal(e.take('toggle-mute', 'desktop'), true);
  // Unknown actions are never held back.
  assert.equal(e.take('something', 'desktop'), true);
  assert.equal(e.take('something', 'page'), true);
});

test('the push to talk key matches by virtual key, modifiers by side', () => {
  const key = (keyCode, code) => ({ keyCode, code });
  assert.equal(isDesktopPttKey(0xA5, key(18, 'AltRight')), true);
  assert.equal(isDesktopPttKey(0xA5, key(18, 'AltLeft')), false);
  assert.equal(isDesktopPttKey(0xA2, key(17, 'ControlLeft')), true);
  assert.equal(isDesktopPttKey(0x56, key(86, 'KeyV')), true);
  assert.equal(isDesktopPttKey(0x75, key(117, 'F6')), true);
  assert.equal(isDesktopPttKey(0x75, key(116, 'F5')), false);
  // Mouse buttons are the hook's; nothing set matches nothing.
  assert.equal(isDesktopPttKey(0x05, key(5, '')), false);
  assert.equal(isDesktopPttKey(0, key(0, '')), false);
});

test('the global mute and deafen keys are told by key and exact modifiers', () => {
  const d = { globalHotkeys: true, muteVk: 77, muteMods: 3, deafenVk: 68, deafenMods: 3 };
  const key = (keyCode, mods = {}) => ({ keyCode, ctrlKey: false, shiftKey: false, altKey: false, metaKey: false, ...mods });
  assert.equal(desktopToggleFor(d, key(77, { ctrlKey: true, shiftKey: true })), 'mute');
  assert.equal(desktopToggleFor(d, key(68, { ctrlKey: true, shiftKey: true })), 'deafen');
  assert.equal(desktopToggleFor(d, key(77, { ctrlKey: true })), null, 'Shift missing');
  assert.equal(desktopToggleFor(d, key(77, { ctrlKey: true, shiftKey: true, altKey: true })), null, 'an extra Alt');
  assert.equal(desktopToggleFor({ ...d, globalHotkeys: false }, key(77, { ctrlKey: true, shiftKey: true })), null, 'global keys off');
  assert.equal(desktopToggleFor(null, key(77, { ctrlKey: true, shiftKey: true })), null, 'not the Windows app');
});
