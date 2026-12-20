// V05 placement trial. The controls only open a local demonstration.
function previewDeviceCheck(card, variant, open) {
  const group = card.querySelector('.join-options');
  const third = group.querySelectorAll('[role=radio]')[2];
  third.hidden = variant !== 'A';
  third.querySelector('small').textContent = 'Test mic and speaker, then choose how to join.';
  card.dataset.check = variant;
  card.querySelector('.device-action')?.remove();
  if (variant === 'A') return third;
  const control = document.createElement('button');
  control.type = 'button';
  control.className = 'device-action';
  control.innerHTML = '<svg class="i s" aria-hidden="true" viewBox="0 0 24 24"><path d="M3 5h8m4 0h6M3 12h3m4 0h11M3 19h11m4 0h3M11 2v6M6 9v6m8 1v6"/></svg><span>Check devices</span>';
  if (variant === 'B') group.after(control);
  else {
    let head = card.querySelector('.device-head');
    if (!head) {
      const title = card.querySelector('h3');
      head = document.createElement('div');
      head.className = 'device-head';
      title.before(head);
      head.append(title);
    }
    head.append(control);
  }
  const hint = document.createElement('kbd');
  hint.textContent = '3';
  control.append(hint);
  control.title = 'Open device tests without joining';
  control.onclick = open;
  return control;
}
// This demonstration never asks for media access or plays a sound.
function previewDevicePanel(card, mode, finish, automatic = false) {
  clearCheckFirst(card);
  const panel = document.createElement('div');
  panel.className = 'join-test device-preview';
  panel.innerHTML = '<p></p><button type="button">Test microphone</button><button type="button">Test speaker</button><button type="button">Done</button>';
  const text = panel.querySelector('p');
  text.setAttribute('role','status');
  text.textContent = 'Selected mode · ' + (mode === 'listen' ? 'Listen only' : 'Join with microphone');
  const [mic, speaker, done] = panel.querySelectorAll('button');
  const hide = [...card.querySelectorAll('.join-options,.join-actions,.device-action')].filter(el=>!el.hidden);
  for (const el of hide) el.hidden = true;
  card.append(panel);
  mic.onclick = () => { text.textContent = 'Preview only · No microphone access.'; };
  speaker.onclick = () => { text.textContent = 'Preview only · No sound will play.'; };
  done.onclick = () => {
    panel.remove();
    for (const el of hide) el.hidden = false;
    finish();
  };
  panel.onkeydown = e => {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      done.click();
    }
  };
  if (automatic) {
    // A second Enter after /join must never start a microphone test.
    const heading = document.createElement('h4');
    heading.textContent = 'Check devices';
    heading.tabIndex = -1;
    panel.prepend(heading);
    heading.focus({preventScroll:true});
  } else mic.focus({preventScroll:true});
}

// V06 applies to an explicit prompt with Check devices as the effective
// preference. Saved modes and ordinary browsing stay on their V04 paths.
function clearCheckFirst(card) {
  card.querySelector('.check-cue')?.remove();
  const hint = card.querySelector('.device-action kbd');
  if (hint) hint.textContent = '3';
  delete card.dataset.checkFirst;
}
function previewCheckFirst(card, variant, open) {
  clearCheckFirst(card);
  if (variant === 'C') return open(true);
  const confirm = card.querySelector('.join-actions > .btn-accent');
  if (variant === 'A') return confirm.focus({preventScroll:true});
  const button = card.querySelector('.device-action');
  const cue = document.createElement('small');
  cue.className = 'check-cue';
  cue.textContent = 'Your preference';
  button.querySelector('span').append(cue);
  const hint = button.querySelector('kbd');
  button.onfocus = () => { if (card.dataset.checkFirst) hint.textContent = 'Enter'; };
  button.onblur = () => { hint.textContent = '3'; };
  card.dataset.checkFirst = 'true';
  button.focus({preventScroll:true});
}
