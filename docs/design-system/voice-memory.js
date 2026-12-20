// V03 is a local preview. Only return proposed changes, never write preferences.
function previewNextJoin(card, variant, saved, mode, reset = false) {
  const box = card.querySelector('.remember input');
  const label = box.closest('label');
  let next = card.querySelector('.next-join');
  if (!next) {
    next = document.createElement('div');
    next.className = 'next-join';
    label.after(next);
  }
  const testing = mode === 'setup';
  const explicit = variant !== 'A' && !!saved;
  const name = key => key === 'mic' ? 'microphone' : 'Listen only';
  const state = [variant,saved,mode].join('-');
  if (!reset && next.dataset.state === state) return next.preview;
  next.dataset.state = state;
  next.replaceChildren();
  label.hidden = explicit || testing;
  next.hidden = !explicit && !testing;
  box.checked = false;
  next.preview = () => box.checked ? mode : saved;
  if (testing) {
    next.textContent = 'Device checks won’t change your choice.';
    next.preview = () => saved;
  } else if (explicit && variant === 'B') {
    const menu = document.createElement('select');
    const caption = document.createElement('label');
    caption.append('Next time', menu);
    next.append(caption);
    menu.add(new Option('Keep ' + name(saved), 'keep'));
    if (saved !== mode) menu.add(new Option('Save ' + name(mode), 'save'));
    menu.add(new Option('Use general setting', 'clear'));
    next.preview = () => menu.value === 'save' ? mode : menu.value === 'clear' ? null : saved;
  } else if (explicit) {
    const caption = document.createElement('label');
    const replace = document.createElement('input');
    replace.type = 'checkbox';
    const action = document.createElement('button');
    action.type = 'button';
    action.className = 'ghost forget-choice';
    const report = document.createElement('span');
    report.className = 'sr-only';
    report.setAttribute('role','status');
    next.append(caption, action, report);
    let forget = false;
    function draw() {
      if (forget) caption.textContent = 'Forget when I join';
      else if (saved === mode) caption.textContent = 'Saved for this room';
      else caption.replaceChildren(replace, 'Save ' + name(mode) + ' instead');
      action.textContent = forget ? 'Undo' : 'Forget';
      action.setAttribute('aria-label', forget ? 'Undo forgetting the saved choice' : 'Forget saved choice for this room');
    }
    action.onclick = () => {
      forget = !forget;
      draw();
      report.textContent = forget ? 'After joining, the next visit will use the general setting.' : 'Forget cancelled.';
    };
    draw();
    next.preview = () => forget ? null : replace.checked ? mode : saved;
  }
  return next.preview;
}
