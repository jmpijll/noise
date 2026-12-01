// Appearance is device-local. Custom palettes store colours, never raw CSS.
(() => {
  const $ = id => document.getElementById(id);
  const body = document.body;
  const theme = $('shell-theme');
  const platform = $('shell-platform');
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
  const group = document.createElement('optgroup');
  group.label = 'Your themes';
  theme.append(group);
  let editingId = null;
  let appliedTokens = [];
  function rebuild() {
    group.replaceChildren(...Array.from(savedThemes, ([id, item]) => new Option(item.name, id)));
    group.hidden = !savedThemes.size;
  }
  try {
    const saved = JSON.parse(localStorage.getItem(storageKey));
    for (const item of saved?.custom ?? []) {
      if (item && /^custom-[a-zA-Z0-9-]+$/.test(item.id) && typeof item.name === 'string' &&
          item.name.trim() && item.name.length <= 40 && hex.test(item.canvas) && hex.test(item.accent)) {
        savedThemes.set(item.id, item);
      }
    }
    rebuild();
    for (const [select, value] of [[platform, saved?.platform], [theme, saved?.theme]]) {
      if (Array.from(select.options).some(option => option.value === value)) select.value = value;
    }
  } catch { /* The editor also works for the current visit without storage. */ }

  function persist() {
    try {
      localStorage.setItem(storageKey, JSON.stringify({
        platform: platform.value, theme: theme.value, custom: [...savedThemes.values()],
      }));
    } catch {}
  }
  const rgb = color => [1, 3, 5].map(i => parseInt(color.slice(i, i + 2), 16));
  function mix(a, b, amount) {
    const target = rgb(b);
    return '#' + rgb(a).map((v, i) => Math.round(v + (target[i] - v) * amount).toString(16).padStart(2, '0')).join('');
  }
  function luminance(color) {
    return rgb(color).reduce((sum, byte, i) => {
      const v = byte / 255;
      return sum + [0.2126, 0.7152, 0.0722][i] * (v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4);
    }, 0);
  }
  function contrast(a, b) {
    const x = luminance(a), y = luminance(b);
    return (Math.max(x, y) + .05) / (Math.min(x, y) + .05);
  }
  function readable(color, surface, ink) {
    for (let step = 0; step < 20; step++) {
      const adjusted = mix(color, ink, step / 20);
      if (contrast(adjusted, surface) >= 4.5) return adjusted;
    }
    return ink;
  }
  function palette(surface, accent) {
    const dark = contrast(surface, '#ffffff') > contrast(surface, '#000000');
    const ink = dark ? '#ffffff' : '#000000';
    const depth = dark ? '#000000' : '#ffffff';
    // Keep near-midrange surfaces on the same side of the text contrast threshold.
    const tint = amount => {
      const color = mix(surface, ink, amount);
      return contrast(color, ink) >= 4.5 ? color : mix(surface, depth, amount);
    };
    const backgrounds = [surface, tint(.06), tint(.10), tint(.14), mix(surface, depth, .12)];
    const hardest = backgrounds.reduce((a, b) => contrast(a, ink) < contrast(b, ink) ? a : b);
    const text = readable(mix(ink, surface, .06), hardest, ink);
    return {tone: dark ? 'dark' : 'light', tokens: {
      canvas: surface, rail: backgrounds[4], bar: mix(surface, depth, .22),
      raised: backgrounds[1], field: tint(.035), hover: backgrounds[2], active: backgrounds[3],
      text, muted: readable(mix(surface, ink, .68), hardest, ink),
      soft: readable(mix(surface, ink, .54), hardest, ink), line: mix(surface, ink, .17),
      accent: readable(accent, hardest, ink), 'accent-fill': accent,
      'on-accent': contrast(accent, '#ffffff') > contrast(accent, '#000000') ? '#ffffff' : '#000000',
      green: readable('#78ba9a', hardest, ink), focus: readable(accent, hardest, ink),
    }};
  }
  function paint(draft) {
    const custom = draft || savedThemes.get(theme.value);
    body.dataset.platform = platform.value;
    body.dataset.theme = custom ? 'custom' : theme.value === 'system' ? (system.matches ? 'dark' : 'light') : theme.value;
    for (const key of appliedTokens) body.style.removeProperty('--' + key);
    appliedTokens = [];
    delete body.dataset.tone;
    body.style.removeProperty('color-scheme');
    if (custom) {
      const {tokens, tone} = palette(custom.canvas, custom.accent);
      body.dataset.tone = tone;
      body.style.colorScheme = tone;
      appliedTokens = Object.keys(tokens);
      for (const key of appliedTokens) body.style.setProperty('--' + key, tokens[key]);
    }
    $('edit-theme').hidden = !savedThemes.has(theme.value);
  }
  const preview = () => paint({canvas: canvas.value, accent: accent.value});
  function openEditor(id) {
    editingId = id;
    const item = savedThemes.get(id);
    $('theme-heading').textContent = item ? 'Edit theme' : 'Create a theme';
    $('delete-theme').hidden = !item;
    name.value = item?.name ?? '';
    name.placeholder = 'My theme';
    name.setCustomValidity('');
    [canvas.value, accent.value] = item ? [item.canvas, item.accent] : presets.Ember;
    editor.showModal();
    preview();
    name.focus();
  }
  $('new-theme').addEventListener('click', () => openEditor(null));
  $('edit-theme').addEventListener('click', () => openEditor(theme.value));
  for (const button of editor.querySelectorAll('[data-palette]')) {
    button.addEventListener('click', () => {
      [canvas.value, accent.value] = presets[button.dataset.palette];
      preview();
    });
  }
  for (const field of [canvas, accent]) field.addEventListener('input', preview);
  name.addEventListener('input', () => name.setCustomValidity(''));
  $('cancel-theme').addEventListener('click', () => editor.close());
  editor.addEventListener('close', () => { paint(); editingId = null; });
  $('theme-form').addEventListener('submit', event => {
    event.preventDefault();
    const label = name.value.trim();
    if (!label || [...savedThemes].some(([id, t]) => id !== editingId && t.name.toLowerCase() === label.toLowerCase())) {
      name.setCustomValidity(label ? 'Choose a different theme name.' : 'Enter a theme name.');
      name.reportValidity();
      return;
    }
    const id = editingId || 'custom-' + crypto.getRandomValues(new Uint32Array(2)).join('-');
    savedThemes.set(id, {id, name: label, canvas: canvas.value, accent: accent.value});
    rebuild();
    theme.value = id;
    persist();
    editor.close();
  });
  $('delete-theme').addEventListener('click', () => {
    if (!savedThemes.has(editingId) || !confirm('Delete this saved theme?')) return;
    savedThemes.delete(editingId);
    rebuild();
    theme.value = 'system';
    persist();
    editor.close();
    $('new-theme').focus();
  });
  for (const select of [theme, platform]) select.addEventListener('change', () => { paint(); persist(); });
  system.addEventListener('change', () => { if (!editor.open) paint(); });
  paint();
})();
