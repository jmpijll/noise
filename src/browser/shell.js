// Resizing is independent of chat and playback state.
(() => {
  const panes = document.querySelector('#panes');
  const handles = ['left', 'right'].map(side => document.querySelector('#split-' + side));
  const settings = document.querySelector('.appearance');
  const storageKey = 'noise.mockup.layout.v1';
  let widths;
  try {
    const saved = JSON.parse(localStorage.getItem(storageKey));
    if (Array.isArray(saved) && saved.length === 2 && saved.every(x => Number.isFinite(x) && x > 0)) widths = saved;
  } catch { /* The preview also works with device storage disabled. */ }

  function persist() {
    try { localStorage.setItem(storageKey, JSON.stringify(widths ?? null)); } catch {}
  }
  function apply() {
    const width = panes.clientWidth;
    if (width <= 650) return;
    const minimum = width < 860 ? 120 : 150;
    const maxTotal = width - (width < 860 ? 245 : 330) - 2;
    const selectors = ['.navpane', '.peoplepane'];
    const properties = ['--left', '--right'];
    if (widths) {
      const desired = widths.map(fraction => Math.max(0, fraction * width - minimum));
      const scale = Math.min(1, (maxTotal - 2 * minimum) / (desired[0] + desired[1] || 1));
      desired.forEach((value, i) => panes.style.setProperty(properties[i], Math.floor(minimum + value * scale) + 'px'));
    } else {
      properties.forEach(name => panes.style.removeProperty(name));
    }
    const actual = selectors.map(selector => panes.querySelector(selector).getBoundingClientRect().width);
    handles.forEach((handle, i) => {
      handle.setAttribute('aria-valuemin', minimum);
      handle.setAttribute('aria-valuemax', Math.round(maxTotal - actual[1-i]));
      handle.setAttribute('aria-valuenow', Math.round(actual[i]));
      handle.setAttribute('aria-valuetext', Math.round(actual[i]) + ' pixels');
    });
  }
  function resize(i, target, save) {
    const width = panes.clientWidth;
    const actual = ['.navpane', '.peoplepane'].map(s => panes.querySelector(s).getBoundingClientRect().width);
    actual[i] = Math.max(Number(handles[i].getAttribute('aria-valuemin')), Math.min(target, Number(handles[i].getAttribute('aria-valuemax'))));
    widths = actual.map(n => n / width);
    apply();
    if (save) persist();
  }
  handles.forEach((handle, i) => {
    handle.addEventListener('pointerdown', e => {
      if (e.button !== 0) return;
      handle.setPointerCapture(e.pointerId);
      handle.classList.add('dragging');
      e.preventDefault();
    });
    handle.addEventListener('pointermove', e => {
      if (!handle.hasPointerCapture(e.pointerId)) return;
      const bounds = panes.getBoundingClientRect();
      resize(i, i === 0 ? e.clientX - bounds.left : bounds.right - e.clientX, false);
    });
    handle.addEventListener('lostpointercapture', () => { handle.classList.remove('dragging'); persist(); });
    handle.addEventListener('keydown', e => {
      if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key)) return;
      const current = Number(handle.getAttribute('aria-valuenow'));
      const step = (e.shiftKey ? 40 : 12) * (i === 0 ? 1 : -1);
      const target = e.key === 'Home' ? 0 : e.key === 'End' ? Infinity : current + (e.key === 'ArrowRight' ? step : -step);
      e.preventDefault();
      resize(i, target, true);
    });
  });
  document.querySelector('#equal-layout').addEventListener('click', () => { widths = [1/3, 1/3]; apply(); persist(); });
  document.querySelector('#reset-layout').addEventListener('click', () => { widths = undefined; apply(); persist(); });
  function platformNote() {
    const note = document.querySelector('#platform-note');
    if (!note) return;
    note.textContent = document.querySelector('#shell-platform').value === 'web'
      ? 'On the web, keep the tab open to read cached chat offline.'
      : 'On Windows, cached chat can reopen while the host is offline.';
  }
  document.querySelector('#shell-platform').addEventListener('change', platformNote);
  document.addEventListener('pointerdown', e => {
    if (!settings.contains(e.target) && !document.getElementById('theme-editor').open) settings.open = false;
  });
  settings.addEventListener('keydown', e => {
    if (e.key === 'Escape') { settings.open = false; settings.querySelector('summary').focus(); }
  });
  new ResizeObserver(apply).observe(panes);
  platformNote();
  apply();
})();
