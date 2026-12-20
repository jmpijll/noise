// V07 changes only the presentation. Keep the three stored values and the
// V04 direct-join rules identical across trials. No settings are saved here.
function previewVoicePreference(row, variant, current) {
  const stacked = variant === 'C';
  const choices = [
    ['mic','Use microphone','Turn on my mic right away in rooms where I saved that choice. Ask if nothing is saved.'],
    ['listen','Listen only','Join with my mic off. Ask first if I saved “Join with microphone” for the room.'],
    ['setup',variant === 'A' ? 'Check devices' : 'Ask before using mic',
      'Ask before turning on my mic, even if I saved “Join with microphone” for the room.' +
        (variant === 'A' ? ' Device tests are optional.' : '')],
  ];
  row.dataset.preference = variant;
  row.innerHTML = '<div><b id="sr-jm">When joining voice</b><small id="sd-jm">For /join and member invites. A saved “Listen only” choice always keeps my mic off.</small></div>' +
    '<div id="join-mode" role="radiogroup" aria-labelledby="sr-jm" aria-describedby="sd-jm"></div>';
  const group = row.querySelector('#join-mode');
  if (row.ownerDocument.getElementById('scope-media')) group.setAttribute('aria-describedby','sd-jm scope-media');
  const help = row.querySelector('#sd-jm');
  const note = document.createElement('span');
  note.className = 'mode-note';
  if (!stacked) {
    group.className = 'seg2 wrap-segments';
    help.append(note);
  }
  const refresh = () => {
    const active = group.querySelector(':checked').value;
    for (const detail of note.children) detail.style.visibility = detail.dataset.mode === active ? 'visible' : 'hidden';
  };
  for (const [value,name,explanation] of choices) {
    const label = document.createElement('label');
    const radio = document.createElement('input');
    radio.type = 'radio';
    radio.name = 'join-mode';
    radio.value = value;
    radio.checked = value === current;
    const title = document.createElement('span');
    title.textContent = name;
    const detail = document.createElement(stacked ? 'small' : 'span');
    detail.textContent = explanation;
    detail.dataset.mode = value;
    if (stacked) {
      detail.id = 'mode-info-' + value;
      radio.setAttribute('aria-describedby',detail.id);
      radio.setAttribute('aria-label',name);
      title.append(detail);
    } else note.append(detail);
    label.append(radio,title);
    group.append(label);
  }
  group.onchange = refresh;
  refresh();
}

// V08 moves the same radios so changing the example keeps the current value.
function previewVoicePlacement(page, placement) {
  const row = page.querySelector('[data-row="joinmode"]');
  const more = page.querySelector('#prefs-more');
  const button = page.querySelector('#more-voice');
  const heading = more.querySelector('.card-h');
  const name = placement === 'A' ? 'Levels and joining' : 'More audio settings';
  heading.firstChild.textContent = name;
  button.title = 'Show ' + name.toLowerCase();
  const card = page.querySelector('#join-preference-card') || document.createElement('div');
  if (placement === 'A') {
    more.insertBefore(row,more.querySelector('[data-row="previews"]'));
    card.remove();
  } else {
    card.className = 'card';
    card.id = 'join-preference-card';
    card.append(row);
    page.querySelector(placement === 'B' ? '#prefs-advanced' : '#prefs-microphone').before(card);
  }
}
