// Appearance is device-local (theme, message density, statusline on/off). Built-in themes are token blocks in tokens.css;
// custom themes store two colours, never raw CSS, and palette.js derives the
// full token set from them. Message density retunes the --msg-* tokens.
(() => {
  const $ = id => document.getElementById(id);
  const body = document.body;
  const {derive} = globalThis.NoisePalette;
  // id → [label, tone, description]. Order is the library order; the first
  // four ids are part of the settings test (scripts/browser/workspace-settings.mjs).
  const BUILT_INS = new Map([
    ['system', ['System', null, 'Follow this device’s light or dark appearance']],
    ['dark', ['Dark', 'dark', 'Graphite with Noise amber']],
    ['light', ['Light', 'light', 'Soft white with deep amber']],
    ['nord', ['Nord', 'dark', 'Polar night with frost blue']],
    ['midnight', ['Midnight', 'dark', 'Deep navy with sky blue']],
    ['ember', ['Ember', 'dark', 'Warm charcoal with glowing orange']],
    ['lagoon', ['Lagoon', 'dark', 'Deep teal with aqua']],
    ['rose', ['Rosé', 'dark', 'Dark plum with rose quartz']],
    ['dusk', ['Dusk', 'dark', 'Still gradient · muted violet and raspberry']],
    ['ocean', ['Ocean', 'dark', 'Still gradient · deep blue and teal']],
    ['aurora', ['Aurora', 'dark', 'Animated gradient · northern lights']],
    ['afterglow', ['Afterglow', 'dark', 'Animated gradient · copper and plum']],
    ['contrast', ['High contrast', 'dark', 'Black, white and signal yellow']],
    ['paper', ['Paper', 'light', 'Warm paper with ink blue']],
  ]);
  const DENSITIES = ['compact', 'default', 'comfy'];
  const DEFAULT_THEME = 'dark';
  let selected = DEFAULT_THEME;
  let density = 'default';
  let statusline = false, shareDetails = false, hints = false, motion = true;
  const reduced = matchMedia('(prefers-reduced-motion: reduce)');
  const library = $('theme-library');
  const editor = $('theme-editor');
  const name = $('theme-name');
  const canvas = $('theme-canvas');
  const accent = $('theme-accent');
  const system = matchMedia('(prefers-color-scheme: dark)');
  const storageKey = 'noise.mockup.appearance.v1';
  const presets = {
    Ember: ['#201c1e', '#ffb562'],
    Lagoon: ['#14282c', '#73e0c3'],
    Parchment: ['#f4ecde', '#a24234'],
  };
  const hex = /^#[0-9a-f]{6}$/i;
  const savedThemes = new Map();
  let editingId = null;
  let appliedTokens = [];

  function sampleFor(id) {
    const sample = document.createElement('span');
    sample.className = 'theme-sample';
    sample.setAttribute('aria-hidden', 'true');
    const item = savedThemes.get(id);
    if (item) {
      const {tokens} = derive(item.canvas, item.accent);
      for (const [key, value] of Object.entries(tokens)) sample.style.setProperty('--' + key, value);
    } else sample.dataset.theme = id;
    sample.append(document.createElement('i'), document.createElement('b'), document.createElement('em'));
    return sample;
  }
  function rebuild() {
    library.replaceChildren();
    const entries = [...[...BUILT_INS].map(([id, [label, , note]]) => [id, label, note]),
      ...Array.from(savedThemes, ([id, item]) => [id, item.name, 'Your theme'])];
    for (const [id, label, note] of entries) {
      const card = document.createElement('label');
      card.className = 'theme-card';
      card.title = note;
      const input = document.createElement('input');
      input.type = 'radio'; input.name = 'noise-palette'; input.value = id;
      input.setAttribute('aria-label', label);
      input.addEventListener('change', () => {
        selected = input.value; paint(); persist();
      });
      const caption = document.createElement('span'); caption.textContent = label;
      if (id === 'system') {
        const pair = document.createElement('span');
        pair.className = 'theme-duo'; pair.setAttribute('aria-hidden', 'true');
        pair.append(sampleFor('light'), sampleFor('dark'));
        card.append(input, pair, caption);
      } else card.append(input, sampleFor(id), caption);
      library.append(card);
    }
  }
  try {
    const saved = JSON.parse(localStorage.getItem(storageKey));
    for (const item of saved?.custom ?? []) {
      if (item && /^custom-[a-zA-Z0-9-]+$/.test(item.id) && typeof item.name === 'string' &&
          item.name.trim() && item.name.length <= 40 && hex.test(item.canvas) && hex.test(item.accent)) {
        savedThemes.set(item.id, item);
      }
    }
    if (BUILT_INS.has(saved?.theme) || savedThemes.has(saved?.theme)) selected = saved.theme;
    if (DENSITIES.includes(saved?.density)) density = saved.density;
    // Earlier versions stored the old on-by-default value on every theme edit.
    statusline = saved?.developerStats === true;
    shareDetails = saved?.shareDetails === true;
    hints = saved?.shortcutHints === true;
    motion = saved?.animations !== false;
  } catch { /* The editor also works for the current visit without storage. */ }

  function persist() {
    try {
      localStorage.setItem(storageKey, JSON.stringify({
        theme: selected, density, developerStats: statusline, shareDetails, shortcutHints: hints, animations: motion, custom: [...savedThemes.values()],
      }));
    } catch {}
  }
  function paint(draft) {
    const custom = draft || savedThemes.get(selected);
    const id = custom ? 'custom' : selected === 'system' ? (system.matches ? 'dark' : 'light') : selected;
    body.dataset.theme = id;
    for (const key of appliedTokens) body.style.removeProperty('--' + key);
    appliedTokens = [];
    body.style.removeProperty('color-scheme');
    if (custom) {
      const {tokens, tone} = derive(custom.canvas, custom.accent);
      body.dataset.tone = tone;
      body.style.colorScheme = tone;
      appliedTokens = Object.keys(tokens);
      for (const key of appliedTokens) body.style.setProperty('--' + key, tokens[key]);
    } else body.dataset.tone = BUILT_INS.get(id)?.[1] ?? 'dark';
    body.dataset.density = density;
    body.dataset.shareDetails = shareDetails ? 'on' : 'off';
    body.dataset.statusline = statusline ? 'on' : 'off';
    const showHints = hints && body.dataset.keyboardTools !== 'hidden';
    body.dataset.shortcutHints = showHints ? 'on' : 'off';
    for (const control of document.querySelectorAll('[data-hint-key]')) {
      control.dataset.hintTitle ??= control.title;
      control.title = control.dataset.hintTitle + (showHints ? ' (' + control.dataset.hintKey + ')' : '');
    }
    if ($('shortcut-hints')) $('shortcut-hints').checked = hints;
    const animate = motion && !reduced.matches;
    const mode = animate ? 'on' : 'off';
    if (document.documentElement.dataset.motion !== mode) {
      document.documentElement.dataset.motion = mode;
      window.dispatchEvent(new CustomEvent('noise-motion-change', { detail: animate }));
    }
    for (const id of ['motion-on', 'reduce-motion']) {
      const input = $(id);
      if (!input) continue;
      input.checked = id === 'motion-on' ? animate : !animate;
      input.disabled = reduced.matches;
    }
    if ($('reduce-help')) $('reduce-help').textContent = reduced.matches
      ? 'Reduced motion is enabled on your device.'
      : 'Keep themes and avatars still and skip interface animations.';
    if ($('share-details-on')) $('share-details-on').checked = shareDetails;
    if ($('statusline-on')) $('statusline-on').checked = statusline;
    $('settings-edit-theme').hidden = !savedThemes.has(selected);
    for (const input of library.querySelectorAll('input')) input.checked = input.value === selected;
    for (const input of document.querySelectorAll('input[name="noise-density"]')) input.checked = input.value === density;
  }
  for (const input of document.querySelectorAll('input[name="noise-density"]')) {
    input.addEventListener('change', () => {
      if (!input.checked || !DENSITIES.includes(input.value)) return;
      density = input.value; paint(); persist();
    });
  }
  reduced.addEventListener('change', () => paint());
  $('shortcut-hints')?.addEventListener('change', (e) => {
    hints = e.target.checked; paint(); persist();
    window.dispatchEvent(new CustomEvent('noise:keybinds'));
  });
  for (const id of ['motion-on', 'reduce-motion']) {
    $(id)?.addEventListener('change', (e) => {
      motion = id === 'motion-on' ? e.target.checked : !e.target.checked;
      paint(); persist();
    });
  }
  $('share-details-on')?.addEventListener('change', (e) => {
    shareDetails = e.target.checked; paint(); persist();
  });
  $('statusline-on')?.addEventListener('change', (e) => {
    statusline = e.target.checked; paint(); persist();
    window.dispatchEvent(new CustomEvent('noise:statusline', { detail: statusline }));
  });
  const preview = () => paint({canvas: canvas.value, accent: accent.value});
  function openEditor(id) {
    editingId = id;
    const item = savedThemes.get(id);
    $('theme-heading').textContent = item ? 'Edit theme' : 'Create a theme';
    $('save-theme').textContent = item ? 'Save theme' : 'Create theme';
    $('delete-theme').hidden = !item;
    name.value = item?.name ?? '';
    name.placeholder = 'My theme';
    name.setCustomValidity('');
    [canvas.value, accent.value] = item ? [item.canvas, item.accent] : presets.Ember;
    editor.showModal();
    preview();
    name.focus();
  }
  $('settings-create-theme').addEventListener('click', () => openEditor(null));
  $('settings-edit-theme').addEventListener('click', () => openEditor(selected));
  // Starting palettes: one button per preset, its swatch is the preset's accent.
  for (const [label, colours] of Object.entries(presets)) {
    const button = document.createElement('button');
    const chip = document.createElement('i');
    button.type = 'button';
    button.dataset.palette = label;
    chip.style.setProperty('--chip', colours[1]);
    button.append(chip, label);
    button.addEventListener('click', () => {
      [canvas.value, accent.value] = colours;
      preview();
    });
    $('starter-palettes').append(button);
  }
  for (const field of [canvas, accent]) field.addEventListener('input', preview);
  name.addEventListener('input', () => name.setCustomValidity(''));
  $('cancel-theme').addEventListener('click', () => editor.close());
  editor.addEventListener('close', () => { paint(); editingId = null; });
  $('theme-form').addEventListener('submit', event => {
    event.preventDefault();
    const label = name.value.trim();
    const taken = [...BUILT_INS.values()].some(([builtIn]) => builtIn.toLowerCase() === label.toLowerCase()) ||
      [...savedThemes].some(([id, t]) => id !== editingId && t.name.toLowerCase() === label.toLowerCase());
    if (!label || taken) {
      name.setCustomValidity(label ? 'Choose a different theme name.' : 'Enter a theme name.');
      name.reportValidity();
      return;
    }
    const id = editingId || 'custom-' + crypto.getRandomValues(new Uint32Array(2)).join('-');
    savedThemes.set(id, {id, name: label, canvas: canvas.value, accent: accent.value});
    rebuild();
    selected = id;
    persist();
    editor.close();
  });
  $('delete-theme').addEventListener('click', () => {
    const id = editingId;
    const item = savedThemes.get(id);
    if (!item || !editor.open) return;
    const previous = selected;
    savedThemes.delete(id);
    rebuild();
    selected = DEFAULT_THEME;
    persist();
    editor.close();
    $('settings-create-theme').focus();
    library.dispatchEvent(new CustomEvent('noise:theme-deleted', { detail: {
      name: item.name,
      restore() {
        savedThemes.set(id, item);
        selected = previous;
        rebuild();
        paint();
        persist();
        $('settings-edit-theme').focus();
      },
    } }));
  });
  // Touch keyboards commonly emit composition events or keys without a
  // physical code. Keep the saved hint preference separate from detection.
  let hardwareKey = false;
  function keyboardTools() {
    const hidden = body.dataset.layout === 'phone' && !hardwareKey && !window.__noiseDesktop;
    if (hidden === (body.dataset.keyboardTools === 'hidden')) return;
    body.dataset.keyboardTools = hidden ? 'hidden' : 'shown';
    for (const control of document.querySelectorAll('[data-page="keybinds"], #sl-shortcuts, #sd-mode, .row:has(#shortcut-hints)')) control.hidden = hidden;
    if (!editor.open) paint();
    window.dispatchEvent(new CustomEvent('noise:keybinds'));
  }
  window.addEventListener('noise:layout', keyboardTools);
  window.addEventListener('keydown', function detect(event) {
    if (!event.isTrusted || !event.code || event.code === 'Unidentified' || event.key === 'Unidentified' || event.key === 'Process' || event.isComposing || event.keyCode === 229) return;
    hardwareKey = true;
    window.removeEventListener('keydown', detect, true);
    keyboardTools();
  }, true);
  system.addEventListener('change', () => { if (!editor.open) paint(); });
  rebuild();
  paint();
  keyboardTools();
})();
