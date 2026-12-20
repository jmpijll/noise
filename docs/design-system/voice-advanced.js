// V13 keeps the same focusable action and selected device across trials.
function previewOutputPicker(page, choice) {
  const row = page.querySelector('[data-row=out]');
  const button = row.querySelector('#choose-output');
  page.dataset.devices = 'B';
  page.dataset.picker = choice;
  button.hidden = choice === 'off';
  if (choice === 'C') row.querySelector('small').after(button);
  else row.querySelector('#play-test-sound').after(button);
}

// V09 local example. Reuse the same input nodes when comparing arrangements.
function advancedExample(host) {
  const rows = new Map([...host.querySelectorAll('[data-row]')].map(row => [row.dataset.row,row]));
  function card(name, ...items) {
    const box = document.createElement('div');
    box.className = 'card';
    if (name) {
      const title = document.createElement('div');
      title.className = 'card-h';
      title.textContent = name;
      box.append(title);
    }
    for (const key of items) box.append(rows.get(key));
    host.append(box);
    return box;
  }
  function draw(variant, volume = 'A') {
    host.replaceChildren();
    host.dataset.advanced = variant;
    if (variant === 'C') {
      card('Microphone','agc','gain','fallback');
      card('Playback','voicevol','sbvol','duck','streamduck');
      if (!rows.get('previews').hidden) card('Stream previews','previews');
      return;
    }
    const split = variant === 'A';
    if (split) card('Advanced','agc','duck');
    const box = card('');
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'card-h audio-toggle';
    button.innerHTML = '<span></span><small></small><svg class="i s" aria-hidden="true" viewBox="0 0 24 24"><path d="m6 9 6 6 6-6"/></svg>';
    button.firstChild.textContent = split ? 'More audio settings' : 'Advanced';
    const panel = document.createElement('div');
    panel.id = 'advanced-options';
    button.setAttribute('aria-controls',panel.id);
    button.setAttribute('aria-expanded','false');
    panel.hidden = true;
    if (!split) panel.append(rows.get('agc'),rows.get('duck'));
    for (const key of ['gain','voicevol','sbvol','streamduck','fallback','previews']) panel.append(rows.get(key));
    button.onclick = () => {
      panel.hidden = !panel.hidden;
      button.setAttribute('aria-expanded',String(!panel.hidden));
    };
    box.append(button,panel);
    // V10 reuses the sliders, their values and their accessible descriptions.
    if (variant === 'B' && volume !== 'A') {
      const doc = host.ownerDocument;
      const output = doc.querySelector('#prefs-playback [data-row="out"]');
      output.after(rows.get('voicevol'));
      if (volume === 'C') {
        doc.querySelector('#prefs-microphone [data-row="mic"]').after(rows.get('gain'));
        rows.get('voicevol').after(rows.get('sbvol'));
      }
    }
    count();
  }
  function count() {
    const summary = host.querySelector('.audio-toggle small');
    if (summary) summary.textContent = host.querySelectorAll('#advanced-options > .row:not([hidden])').length + ' settings';
  }
  function previews(show) {
    rows.get('previews').hidden = !show;
    if (host.dataset.advanced === 'C') draw('C');
    else count();
  }
  function find(key) {
    const row = rows.get(key);
    if (!row || row.hidden) return false;
    const field = row.querySelector('input:enabled');
    if (!field) return false;
    if (row.closest('#advanced-options')?.hidden) host.querySelector('.audio-toggle').click();
    row.scrollIntoView({block:'center',behavior:'instant'});
    field.focus({preventScroll:true});
    return true;
  }
  // V11. Keep the native input and its live value separate from the scale.
  function scale(choice) {
    for (const key of ['gain','voicevol','sbvol']) {
      const field = rows.get(key).querySelector('.range-field');
      const input = field.querySelector('input');
      const boosted = input.max === '200';
      field.querySelector('.level-scale')?.remove();
      if (choice === 'A' || (choice === 'B' && !boosted)) continue;
      const marks = document.createElement('span');
      marks.className = 'level-scale';
      marks.setAttribute('aria-hidden','true');
      function mark(pos, value) {
        const label = document.createElement('span');
        label.className = pos;
        label.textContent = value + '%';
        marks.append(label);
      }
      if (choice === 'C') mark('start',0);
      if (boosted) mark('mid',100);
      if (choice === 'C') mark('end',input.max);
      field.append(marks);
    }
  }
  return {draw,previews,find,scale};
}
