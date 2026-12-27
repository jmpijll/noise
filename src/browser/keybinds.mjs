// Settings › Keybinds (UX work package 9). A self-contained page: settings
// mounts it into any element, so work package 10's full-screen settings can
// mount it unchanged. Record a key, see where it works, and get a warning
// before a key collides with the browser or with another action. Bindings
// live in shortcuts.mjs (per device) and apply at once.
//
// Windows global voice keys are captured and saved by the desktop bridge.
import { icon } from './icons.mjs';
import * as Keys from './shortcuts.mjs';
import { whereText } from './palette.mjs';
import { el, kbd } from './dom.mjs';
import { isMacApp, macHotkey } from './mac-settings.mjs';


// options:
//   desktop()            the Windows app's hotkey state ({ globalHotkeys,
//                        pttEnabled, pttLabel }) or null in a browser
//   captureDesktopPtt()  records the global push-to-talk key (bridge)
//   signal               ends the page's listeners
export function mountKeybinds(root, { desktop = () => null, captureDesktopPtt = null, saveDesktopHotkey = null, cancelDesktopCapture = null, toast, signal } = {}) {
  let desktopError = null;
  let desktopCapture = null;
  let cancelledAt = 0;
  let recording = null; // { id }
  let warning = null; // { id, conflict, combo, reset }
  let drawing = false; // a redraw moves focus; that blur is not the user's
  const modern = Keys.hasVoiceHotkeys();
  const scopes = new Map();
  for (const id of modern ? Keys.macVoiceActions : isMacApp() ? ['mute'] : []) {
    const saved = Keys.macKey(id);
    scopes.set(id, { combo:Keys.binding(id), code:saved?.key || '', global:!!saved?.global, revision:0 });
  }
  const live = el('p', 'kb-feedback');
  live.setAttribute('role', 'status');
  live.id = 'keybinds-status';
  const list = el('div', 'kb-list');
  list.setAttribute('role', 'list');
  list.setAttribute('aria-label', 'Keybinds');
  const reset = el('button', 'btn kb-reset-all', 'Reset all keys');
  reset.type = 'button';
  reset.onclick = () => {
    stop();
    warning = null;
    const undo = Keys.resetAll();
    // Reset all is disabled now: focus goes to the first key.
    list.querySelector('[data-ctl^="record:"]')?.focus();
    live.textContent = '';
    toast('All keys reset', '', () => {
      if (!undo()) return toast('Keys have changed since the reset.', 'err');
      reset.focus();
      toast('Keybinds restored');
    });
  };
  list.title = 'Single letters work outside text fields.';
  root.replaceChildren(live, list, reset);

  const say = (text) => { live.textContent = text; };
  // A key nobody has: the warning that says so (no conflict is "free").
  const freeNow = (w) => ({ kind: 'free', title: Keys.keyLabel(w.combo) + ' is free now', text: 'Use it for ' + Keys.shortcut(w.id).label.toLowerCase() + '?' });
  const same = (a, b) => (a?.kind || 'free') === (b?.kind || 'free') && a?.other === b?.other && (!a || !b || a.title === b.title);
  // Everything the recorder checks, for the key a warning is about: the
  // refusal its keydown gave (`typed`: AltGr typing a character, a dead
  // key), then the browser's, editing and fixed keys and the holder
  // (Keys.conflict). Asked again on every re-check, so a refused key never
  // turns into "free now".
  const validate = (w) => w.typed || Keys.conflict(w.id, w.combo, { desktop: desktop() });
  // An open warning describes the bindings as they were when it was shown.
  // Another tab can change them meanwhile: ask again, and when the answer
  // changed, show the new one (true) so it is confirmed again.
  function recheck() {
    if (!warning) return false;
    const now = validate(warning);
    if (same(now, warning.conflict)) return false;
    warning = { ...warning, conflict: now || freeNow(warning) };
    return true;
  }

  // Redraws keep keyboard focus: the focused control is found again by its
  // stable `data-ctl` (action and part), or failing that its row's key.
  function draw() {
    const d = desktop();
    const focused = list.contains(document.activeElement) ? document.activeElement : null;
    const ctl = focused?.dataset.ctl || null;
    const rowId = focused?.closest('.kbrow-wrap')?.dataset.id || null;
    const rows = [];
    for (const s of Keys.rebindable()) rows.push(row(s, d));
    drawing = true;
    try {
      list.replaceChildren(...rows);
      reset.disabled = Keys.rebindable().every((s) => Keys.isDefault(s.id));
      if (recording) list.querySelector('[data-record="' + recording.id + '"]')?.focus();
      else if (focused) {
        const again = (ctl && list.querySelector('[data-ctl="' + CSS.escape(ctl) + '"]'))
          || (rowId && list.querySelector('.kbrow-wrap[data-id="' + CSS.escape(rowId) + '"] [data-ctl]'));
        again?.focus({ preventScroll: true });
      }
    } finally { drawing = false; }
  }

  function row(s, d) {
    const wrap = el('div', 'kbrow-wrap');
    wrap.setAttribute('role', 'listitem');
    wrap.dataset.id = s.id;
    const line = el('div', 'kbrow');
    const name = el('span', 'kb-name', s.label);
    name.id = 'kb-name-' + s.id;
    line.append(name);
    const keys = el('span', 'k');
    const globalFixed = d?.globalHotkeys && Keys.DESKTOP_GLOBAL[s.id];
    const combo = globalFixed ? Keys.DESKTOP_GLOBAL[s.id] : Keys.binding(s.id);
    const macScope = scopes.get(s.id);
    const where = macScope ? null : whereText(s, d);
    if (globalFixed) {
      const button = el('button', 'kb-key');
      button.type = 'button';
      button.id = 'binding-' + s.id;
      button.dataset.ctl = 'record:' + s.id;
      const pending = desktopCapture?.id === s.id;
      if (pending) button.append(el('span', 'rec', 'Press a key…'));
      else button.append(kbd(d[s.id + 'Label'] || Keys.keyLabel(combo)));
      button.setAttribute('aria-label', s.label + ': ' + (d[s.id + 'Label'] || Keys.keyLabel(combo)) + '. Change');
      button.onclick = async () => {
        if (!saveDesktopHotkey || desktopCapture) return;
        const capture = { id: s.id, active: true };
        desktopCapture = capture;
        desktopError = null;
        draw();
        try {
          await saveDesktopHotkey(s.id, null, () => capture.active);
          const label = desktop()?.[s.id + 'Label'];
          if (capture.active && label) say(s.label + ' is now ' + label + '.');
        }
        catch (e) {
          if (e?.message === 'Cancelled' && capture.active) cancelledAt = Date.now();
          else if (capture.active) desktopError = { id: s.id, message: e?.message || String(e) };
        } finally {
          if (desktopCapture === capture) desktopCapture = null;
          draw();
        }
      };
      keys.append(button);
    } else {
      const button = el('button', 'kb-key');
      button.type = 'button';
      button.dataset.record = s.id;
      button.id = 'binding-' + s.id;
      button.dataset.ctl = 'record:' + s.id;
      button.setAttribute('aria-describedby', name.id + (where ? ' kb-where-' + s.id : ''));
      paint(button, s);
      button.onclick = () => (recording?.id === s.id ? stop() : start(s.id));
      button.onkeydown = (e) => record(e, s);
      button.onblur = () => { if (!drawing && recording?.id === s.id) stop(false); };
      keys.append(button);
    }
    if (where) {
      const chip = el('span', 'scope' + (where.global ? ' is-global' : ''), where.global ? 'global' : 'in app');
      chip.id = 'kb-where-' + s.id;
      chip.title = where.text;
      keys.append(chip);
    } else if (!macScope) {
      const chip = el('span', 'scope', 'in app');
      chip.id = 'kb-where-' + s.id;
      keys.append(chip);
    }
    const globalDefault = globalFixed && d[s.id + 'Vk'] === (s.id === 'mute' ? 77 : 68) && d[s.id + 'Mods'] === 3;
    if ((globalFixed && !globalDefault) || (!globalFixed && !Keys.isDefault(s.id))) {
      const back = el('button', 'icon-button kb-default');
      back.type = 'button';
      back.dataset.ctl = 'reset:' + s.id;
      back.setAttribute('aria-label', 'Reset ' + s.label + ' to ' + Keys.keyLabel(s.keys));
      back.title = 'Reset to ' + Keys.keyLabel(s.keys);
      back.append(icon('refresh', 0, 'xs'));
      // Reset goes through the same check as recording: when another
      // action has the default key now, it asks instead of sharing it.
      back.onclick = async () => {
        if (globalFixed) {
          desktopError = null;
          try {
            await saveDesktopHotkey(s.id, { vk: s.id === 'mute' ? 77 : 68, mods: 3 });
            say(s.label + ' is back to ' + Keys.keyLabel(s.keys) + '.');
          }
          catch (e) { desktopError = { id: s.id, message: e?.message || String(e) }; }
          draw();
          return;
        }
        stop(false);
        const problem = Keys.resetBinding(s.id, { desktop: desktop() });
        if (problem) {
          warning = { id: s.id, conflict: problem, combo: s.keys, reset: true };
          draw();
          list.querySelector('.kbrow-wrap[data-id="' + s.id + '"] .kb-warn button')?.focus();
          return;
        }
        warning = null;
        say(s.label + ' is back to ' + Keys.keyLabel(s.keys) + '.');
        list.querySelector('[data-record="' + s.id + '"]')?.focus();
      };
      keys.append(back);
    }
    line.append(keys);
    wrap.append(line);
    if (macScope) {
      const label = el('label', 'mac-scope', 'Use shortcut in');
      const scope = el('select');
      scope.id = 'mac-' + s.id + '-scope';
      scope.dataset.ctl = 'scope:' + s.id;
      scope.setAttribute('aria-label', 'Use ' + s.label + ' shortcut in');
      scope.append(new Option('Noise only', 'local'), new Option('Any app during calls', 'global'));
      scope.value = macScope.global ? 'global' : 'local';
      scope.disabled = !!macScope.saving || !combo || (modern && !Keys.macKey(s.id));
      scope.onchange = () => saveScope(s.id, scope.value === 'global');
      label.append(scope);
      wrap.append(label);
    }
    // Where it works, in words, under the row.
    const notes = [];
    if (where && where.text !== 'global' && where.text !== 'outside text fields') notes.push(where.text);
    if (Keys.DESKTOP_GLOBAL[s.id]) {
      notes.push(d && !d.globalHotkeys ? 'Turn on global mute and deafen shortcuts above to use this key in the background.' : '');
    }
    // A combo that may type a character on this layout (shortcuts.mjs
    // mayType, the rule the gate applies): it never fires in a text field.
    if (!globalFixed && Keys.mayType(combo)) notes.push(Keys.MAY_TYPE_NOTE);
    const notesText = notes.filter(Boolean).join(' ');
    if (notesText) wrap.append(el('p', 'kb-note', notesText.charAt(0).toUpperCase() + notesText.slice(1)));
    // Push to talk in the Windows app: its own global key, recorded natively.
    if (s.id === 'ptt' && d) wrap.append(desktopPtt(d));
    if (macScope && Keys.macKey(s.id)?.error && desktopError?.id !== s.id)
      wrap.append(el('p', 'kb-note', 'Couldn’t read this shortcut. Choose a scope to try again.'));
    if (desktopError?.id === s.id) { const error = el('p', 'kb-note', desktopError.message); error.setAttribute('role', 'alert'); wrap.append(error); }
    if (warning?.id === s.id) wrap.append(banner(warning));
    return wrap;
  }

  function cancelCapture() {
    if (!desktopCapture) return;
    desktopCapture.active = false;
    desktopCapture = null;
    Promise.resolve(cancelDesktopCapture?.()).catch(() => {});
    draw();
  }
  // The app's hook passes keys on to the page, so while it records, no Esc
  // may close Settings. Only a plain Esc cancels, as in the hook; a modified
  // Esc is a combination the app records and then refuses with its reason.
  window.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    const plain = !(e.ctrlKey || e.shiftKey || e.altKey || e.metaKey);
    if (!desktopCapture && !(plain && Date.now() - cancelledAt <= 300)) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    if (!plain) return;
    cancelledAt = 0;
    cancelCapture();
  }, { capture: true, signal });

  // The key button's face: the key, "No key", or "Press a key…" while
  // recording. Changed in place, so focus and Tab order stay put.
  function paint(button, s) {
    const combo = Keys.binding(s.id);
    if (recording?.id === s.id) {
      button.replaceChildren(el('span', 'rec', 'Press a key…'));
      button.setAttribute('aria-label', 'Recording a key for ' + s.label + '. Press the keys, or Esc to cancel.');
      button.classList.add('is-recording');
      return;
    }
    button.classList.remove('is-recording');
    if (combo) {
      button.replaceChildren(kbd(Keys.keyLabel(combo)));
      button.setAttribute('aria-label', s.label + ': ' + Keys.keyLabel(combo) + '. Change');
    } else {
      button.replaceChildren(el('span', 'kb-unset', 'No key'));
      button.setAttribute('aria-label', s.label + ': no key. Set one');
    }
  }

  function desktopPtt(d) {
    const line = el('div', 'kbrow kb-sub');
    const name = el('span', 'kb-name', 'Windows app, global');
    name.id = 'kb-name-ptt-global';
    line.append(name);
    const keys = el('span', 'k');
    if (captureDesktopPtt) {
      const button = el('button', 'kb-key');
      button.type = 'button';
      button.id = 'kb-ptt-global';
      button.dataset.ctl = 'ptt-global';
      if (desktopCapture?.id === 'ptt') button.append(el('span', 'rec', 'Press a key or mouse button…'));
      else button.append(kbd(d.pttLabel || 'Not set'));
      button.setAttribute('aria-label', 'Global push-to-talk: ' + (d.pttLabel || 'not set') + '. Change');
      button.onclick = async () => {
        if (!captureDesktopPtt || desktopCapture) return;
        const capture = { id: 'ptt', active: true };
        desktopCapture = capture;
        draw();
        try { if (await captureDesktopPtt(() => capture.active) === 'cancelled' && capture.active) cancelledAt = Date.now(); }
        finally { if (desktopCapture === capture) desktopCapture = null; draw(); }
      };
      button.title = 'Press a key, Mouse 4 or Mouse 5.';
      keys.append(button, el('span', d.pttEnabled ? 'scope is-global' : 'scope', d.pttEnabled ? 'global' : 'Off'));
    } else keys.append(el('span', 'kb-unset', d.pttEnabled ? d.pttLabel || 'Not set' : 'Off'));
    line.append(keys);
    return line;
  }

  function banner(w) {
    const box = el('div', 'banner warn kb-warn');
    box.setAttribute('role', 'alert');
    box.append(icon('alert', 0, 's'));
    const t = el('div', 't');
    t.append(el('b', '', w.conflict.title), document.createTextNode(w.conflict.text));
    box.append(t);
    if (w.conflict.kind === 'duplicate' || w.conflict.kind === 'free') {
      const actions = el('div', 'kb-warn-actions');
      const use = el('button', 'btn', w.conflict.kind === 'free' ? 'Use it' : 'Use it here');
      use.type = 'button';
      use.dataset.action = 'replace';
      use.dataset.ctl = 'replace:' + w.id;
      use.onclick = () => {
        stop(false); // a click that did not move focus still ends recording
        // Who holds the key now, from storage as it is. Nobody: it is taken
        // at once. Someone other than the warning says: the warning changes
        // and asks again. The same holder: it moves here in one step.
        Keys.reload();
        const now = validate(w);
        if (now && (!same(now, w.conflict) || now.kind !== 'duplicate')) {
          warning = { ...w, conflict: now };
          draw();
          say(now.title + '. ' + (now.kind === 'duplicate' ? 'Check and confirm again.' : now.text));
          // The changed warning's own Use it here (a second Enter confirms);
          // the recorder only when the new warning offers nothing.
          (list.querySelector('.kbrow-wrap[data-id="' + w.id + '"] .kb-warn [data-action=replace]') || list.querySelector('[data-record="' + w.id + '"]'))?.focus();
          return;
        }
        const other = now?.other ? Keys.shortcut(now.other) : null;
        warning = null;
        const problem = now
          ? Keys.assign(w.id, w.combo, { desktop: desktop() })
          : Keys.setBinding(w.id, w.combo, { desktop: desktop() });
        if (problem) { warning = { ...w, conflict: problem }; draw(); return; }
        draw();
        say(Keys.shortcut(w.id).label + ' is now ' + Keys.keyLabel(w.combo) + '.' + (other ? ' ' + other.label + ' has no key.' : ''));
        list.querySelector('[data-record="' + w.id + '"]')?.focus();
      };
      const keep = el('button', 'btn ghost', w.reset ? 'Cancel' : 'Keep both as they were');
      keep.type = 'button';
      keep.dataset.action = 'keep';
      keep.dataset.ctl = 'keep:' + w.id;
      keep.onclick = () => {
        stop(false);
        warning = null;
        draw();
        list.querySelector('[data-record="' + w.id + '"]')?.focus();
        if (w.reset) say(Keys.shortcut(w.id).label + ' keeps ' + (Keys.label(w.id) || 'no key') + '.');
      };
      actions.append(use, keep);
      box.append(actions);
    }
    return box;
  }

  function start(id) {
    recording = { id };
    warning = null;
    draw();
    say('Press the keys for ' + Keys.shortcut(id).label + ', or Esc to cancel.');
  }

  // Ends recording. `redraw` false: only the key button changes back, in
  // place, so focus (Tab, a click elsewhere) goes on from where it is.
  function stop(redraw = true) {
    if (!recording) return;
    live.textContent = '';
    const id = recording.id;
    recording = null;
    if (redraw) { draw(); return; }
    const button = list.querySelector('[data-record="' + id + '"]');
    if (button) paint(button, Keys.shortcut(id));
  }

  function record(e, s) {
    if (recording?.id !== s.id) return;
    // An input method's keys (composing, 229, Process, Unidentified) are
    // not keys to record: they pass to the IME, and recording goes on.
    if (Keys.composing(e) || e.key === 'Unidentified') return;
    // Tab and Shift Tab cancel and move focus on from the recorder, as
    // anywhere else; Esc cancels and never reaches the dialog.
    if (e.key === 'Tab' && !e.ctrlKey && !e.metaKey && !e.altKey) {
      stop(false);
      say('Recording cancelled. ' + s.label + ' keeps ' + (Keys.label(s.id) || 'no key') + '.');
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    if (e.key === 'Escape' && !e.shiftKey && !e.ctrlKey && !e.altKey && !e.metaKey) {
      // Cancelled in place: focus stays on the recorder; a warning about a
      // refused key goes with it.
      const had = warning?.id === s.id;
      if (had) warning = null;
      stop(had);
      list.querySelector('[data-record="' + s.id + '"]')?.focus();
      say('Recording cancelled. ' + s.label + ' keeps ' + (Keys.label(s.id) || 'no key') + '.');
      return;
    }
    if (e.repeat) return;
    const combo = Keys.comboFromEvent(e);
    if (!combo) return; // a modifier on its own: keep listening
    // A key that types (AltGr typing a character on this layout, a dead
    // key starting an accent): text fields need it. One that may type on
    // some layouts (no layout map to tell) is taken, with a note.
    const kind = Keys.keyClass(e);
    const typed = kind !== 'types' ? null : e.key === 'Dead'
      ? { kind: 'typed', title: Keys.keyLabel(combo) + ' starts an accent on this layout', text: 'Text fields need it. Pick another combination.' }
      : { kind: 'typed', title: Keys.keyLabel(combo) + ' is AltGr: it types “' + e.key + '” on this layout', text: 'Text fields need it. Pick another combination.' };
    if (scopes.has(s.id) && !typed && !Keys.conflict(s.id, combo)) scopes.get(s.id).code = e.code;
    const problem = typed || Keys.setBinding(s.id, combo, { desktop: desktop() });
    if (problem) {
      // As the mockup draws it: the row keeps recording and the warning
      // stands right under it, so the next key can be pressed at once.
      warning = { id: s.id, conflict: problem, combo, typed };
      draw();
      list.querySelector('[data-record="' + s.id + '"]')?.focus();
      say(problem.title + '. ' + problem.text + ' Press another key, or Esc to cancel.');
      return;
    }
    recording = null;
    warning = null;
    draw();
    say(s.label + ' is now ' + Keys.keyLabel(combo) + '.' + (Keys.mayType(combo) ? ' ' + Keys.MAY_TYPE_NOTE : ''));
    list.querySelector('[data-record="' + s.id + '"]')?.focus();
  }

  async function saveScope(id, global) {
    const item = scopes.get(id);
    const scope = list.querySelector('#mac-' + id + '-scope');
    const focused = document.activeElement === scope;
    const revision = ++item.revision;
    item.saving = true;
    desktopError = null;
    if (scope) scope.disabled = true;
    if (global) list.querySelector('#binding-' + id).disabled = true;
    try {
      const payload = macHotkey(item.combo, global, item.code);
      if (modern) payload.action = id;
      const saved = await window.noiseMac.request('hotkey', payload);
      if (signal?.aborted || revision !== item.revision) return;
      if (saved === false) throw Error('This shortcut is unavailable. Try another combination.');
      item.global = (saved?.global ?? global) === true;
      if (modern) Keys.showMacKey(id, saved?.key != null ? saved : payload);
      say(Keys.shortcut(id).label + (item.global ? ' works in any app during calls.' : ' works in Noise only.'));
    } catch (error) {
      if (signal?.aborted || revision !== item.revision) return;
      desktopError = { id, message: error.message || 'Couldn’t change the shortcut. Try again.' };
    } finally {
      if (revision === item.revision && !signal?.aborted) {
        item.saving = false;
        draw();
        if (focused && document.activeElement === document.body) list.querySelector('#mac-' + id + '-scope')?.focus();
      }
    }
  }
  if (isMacApp() && !modern) {
    const mute = scopes.get('mute');
    mute.saving = true;
    window.noiseMac.request('getHotkey').then(hotkey => {
      if (mute.revision) return;
      mute.global = hotkey?.global === true;
      if (hotkey?.key) mute.code = hotkey.key;
    }).catch(() => {
      desktopError = { id: 'mute', message: 'Couldn’t read the Mac shortcut. Choose a scope to try again.' };
    }).finally(() => { if (!mute.revision) mute.saving = false; if (!signal?.aborted) draw(); });
  }
  // Rebinding, resetting or reassigning a key always clears global use.
  window.addEventListener('noise:keybinds', ({ detail }) => {
    for (const [id, item] of scopes) {
      const combo = Keys.binding(id);
      if (detail?.mac) {
        if (detail.mac === id) {
          const key = Keys.macKey(id);
          item.global = key.global;
          item.code = key.key || '';
          item.combo = combo;
        }
      } else if (item.combo !== combo) {
        item.combo = combo;
        if (recording?.id !== id) item.code = '';
        void saveScope(id, false);
      }
    }
    const changedWarning = recheck();
    draw();
    if (changedWarning) say(warning.conflict.title + '.');
  }, { signal });
  window.addEventListener('noise:keyboard-layout', draw, { signal });
  window.addEventListener('noise-desktop-prefs', () => queueMicrotask(draw), { signal });
  draw();
  return { draw, stop, cancelCapture };
}
