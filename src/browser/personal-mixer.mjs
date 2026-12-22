// The Output section shares Settings' controls, user volume preferences and
// the active picture's stream slider. None of these change what we send.
import { el } from './dom.mjs';
import { icon } from './icons.mjs';

function action(text, run) {
  const button = el('button', 'btn', text);
  button.type = 'button';
  button.onclick = run;
  return button;
}

function slider(title, max, step, onInput, fill) {
  const row = el('label', 'mix-level');
  const label = el('span', 'mix-name', title);
  const input = el('input');
  input.type = 'range';
  input.min = 0;
  input.max = max;
  input.step = step || 1;
  input.setAttribute('aria-label', title);
  // A range announces its own value. Don't also announce each tick of a drag.
  const reading = el('span', 'mix-reading');
  reading.setAttribute('aria-hidden', 'true');
  row.append(label, input, reading);
  const update = value => {
    if (input.value !== String(value)) input.value = value;
    const percent = input.value + '%';
    if (reading.textContent !== percent) {
      reading.textContent = percent;
      input.setAttribute('aria-valuetext', percent);
      fill(input);
    }
  };
  input.oninput = () => {
    update(input.value);
    onInput(input.valueAsNumber);
  };
  return { row, input, label, update };
}

function preference(id, title, fill) {
  const source = document.getElementById(id);
  const control = slider(title, source.max, source.step, value => {
    source.value = value;
    source.dispatchEvent(new Event('input', { bubbles: true }));
  }, fill);
  control.input.dataset.mirrors = id;
  control.refresh = () => control.update(source.value);
  return control;
}

function peopleControls(media, call, fill) {
  const root = el('details', 'mix-people');
  const summary = el('summary');
  const search = el('input', 'mix-search');
  search.type = 'search';
  search.placeholder = 'Find a person';
  search.setAttribute('aria-label', search.placeholder);
  const list = el('div', 'mix-list');
  const empty = el('small', 'mix-empty');
  root.append(summary, search, list, empty);
  const rows = new Map();
  const room = () => media.rooms.get(call.channel);
  const members = () => room()?.occupants ?? [];
  const collator = new Intl.Collator(undefined, { sensitivity: 'base', numeric: true });

  function filter() {
    const term = search.value.trim().toLocaleLowerCase();
    let matches = 0;
    for (const { row, label } of rows.values()) {
      row.hidden = !label.textContent.toLocaleLowerCase().includes(term);
      if (!row.hidden) matches++;
    }
    empty.hidden = matches > 0;
    empty.textContent = rows.size ? 'No matches' : 'No one else in this call';
  }
  search.oninput = () => { filter(); list.scrollTop = 0; };

  function speaking() {
    if (!root.open) return;
    const remote = new Set(room()?.preview?.members?.filter(m => m.speaking).map(m => m.member_id));
    for (const [id, control] of rows) {
      const active = media.speakingMembers.has(id) || remote.has(id);
      if (active === control.speaking) continue;
      control.speaking = active;
      control.row.classList.toggle('is-speaking', active);
      control.input.setAttribute('aria-label', control.label.textContent + ' voice volume' + (active ? ', speaking' : ''));
    }
  }

  // Reuse nodes across roster updates. Defer sorting until the finger lifts
  // so a late join or name change cannot move a slider under an active drag.
  let dragPointer = null;
  list.onpointerdown = e => {
    if (e.target.type !== 'range' || e.button !== 0 || !e.isPrimary || !e.isTrusted) return;
    e.target.setPointerCapture(e.pointerId);
    dragPointer = e.pointerId;
  };
  list.onlostpointercapture = list.onpointerup = list.onpointercancel = e => {
    if (dragPointer !== e.pointerId) return;
    dragPointer = null;
    refresh();
  };
  function refresh() {
    const ids = members().filter(id => id !== media.memberId);
    const heading = 'People · ' + ids.length;
    if (summary.textContent !== heading) summary.textContent = heading;
    if (dragPointer !== null || !root.open) return;
    const name = id => room()?.members?.get(id) || 'Member';
    ids.sort((a, b) => collator.compare(name(a), name(b)) || a - b);
    const present = new Set(ids);
    for (const [id, control] of rows) {
      if (present.has(id)) continue;
      if (control.input === document.activeElement) summary.focus({ preventScroll:true });
      control.row.remove();
      rows.delete(id);
    }
    if (ids.length < 8) {
      if (document.activeElement === search) summary.focus({ preventScroll:true });
      search.value = '';
    }
    search.hidden = ids.length < 8;
    ids.forEach((id, i) => {
      let control = rows.get(id);
      if (!control) {
        control = slider('', 200, 5, value => {
          if (media.call === call && members().includes(id)) media.setUserVolume(id, value);
        }, fill);
        control.row.dataset.memberId = id;
        control.label.after(icon('vol', 14, 'mix-speaking'));
        rows.set(id, control);
      }
      if (control.label.textContent !== name(id)) {
        control.label.textContent = control.label.title = name(id);
        control.speaking = null;
      }
      control.update(media.getUserVolume(id));
      if (list.children[i] !== control.row) {
        const focused = document.activeElement === control.input;
        list.insertBefore(control.row, list.children[i] || null);
        if (focused) control.input.focus({ preventScroll:true });
      }
    });
    filter();
    speaking();
  }
  root.ontoggle = refresh;
  return { root, refresh, speaking };
}

const amounts = new Map([[0, 'Off'], [40, 'A little'], [75, 'A lot']]);

function streamControls(media, call, fill) {
  const root = el('div', 'mix-stream');
  const none = el('small', 'mix-empty', 'No stream audio');
  const detail = el('div');
  const header = el('div', 'mix-header');
  const title = el('span', 'mix-name');
  const info = el('small', 'mix-effective');
  const error = el('small', 'mix-failure');
  error.setAttribute('role', 'status');
  const choices = el('details', 'mix-duck');
  const current = el('summary');
  current.title = 'Lower stream audio while people talk';
  const options = el('div', 'mix-segments');
  options.setAttribute('role', 'group');
  options.setAttribute('aria-label', 'Lower stream audio while people talk');
  for (const [amount, label] of amounts) {
    const button = action(label, () => {
      media.setStreamDuck(amount);
      choices.open = false;
      current.focus({ preventScroll:true });
    });
    button.dataset.amount = amount;
    options.append(button);
  }
  choices.append(current, options);
  root.append(none, detail, choices);
  let selected, volume;
  const isCurrent = view => media.call === call && media.game?.view === view;
  function bind(view) {
    // Bind changes to this particular stream. A pointer down on Ana's
    // slider must never change Noor's volume if sound switches mid-drag.
    let pending = null;
    const save = () => {
      if (pending == null) return;
      media.rememberStreamVolume(view.track.member_id, pending);
      pending = null;
    };
    const reset = action('', () => {
      if (!isCurrent(view)) return;
      if (!media.resetStreamVolume(view)) {
        error.textContent = 'Could not clear the saved stream volume.';
        return;
      }
      pending = null;
      volume.input.focus({ preventScroll:true });
    });
    const control = slider(view.name + '’s stream volume', 100, 1, value => {
      if (!isCurrent(view)) return;
      pending = value;
      view.volSlider.value = value;
      view.volSlider.dispatchEvent(new Event('input', { bubbles:true }));
    }, fill);
    control.input.onchange = control.input.onblur = save;
    control.label.textContent = 'Volume';
    header.replaceChildren(title, reset);
    error.textContent = '';
    detail.replaceChildren(header, control.row, info, error);
    return { ...control, reset, save };
  }
  function refresh() {
    const view = media.game?.view;
    const duck = media.preferences?.streamDuck ?? 0;
    const caption = 'Lower stream audio · ' + (amounts.get(duck) ?? 'Off');
    if (current.textContent !== caption) current.textContent = caption;
    for (const button of options.children) button.setAttribute('aria-pressed', String(Number(button.dataset.amount) === duck));
    if (selected !== view) {
      // Removing a dragged range need not fire change or blur.
      volume?.save();
      if (detail.contains(document.activeElement)) current.focus({ preventScroll:true });
      selected = view;
      volume = view ? bind(view) : null;
      if (!view) detail.replaceChildren();
    }
    none.hidden = !!view;
    detail.hidden = !view;
    if (!view) return;
    const name = view.name + '’s stream';
    if (title.textContent !== name) {
      title.textContent = title.title = name;
      volume.input.setAttribute('aria-label', name + ' volume');
    }
    const base = Math.round((media.gameVolume ?? 1) * 100);
    const resetText = 'Use default · ' + base + '%';
    if (volume.reset.textContent !== resetText) volume.reset.textContent = resetText;
    volume.reset.hidden = view.volume == null;
    volume.update(view.volume == null ? base : Math.round(view.volume * 100));
    // Reserve the same line while speech starts and stops. No live region.
    info.hidden = !duck;
    const playing = 'Playing at ' + Math.round(media.duckedGameVolume(view) * 100) + '%' +
      (duck && media.streamDucked ? ' while people talk' : '');
    if (info.textContent !== playing) info.textContent = playing;
  }
  return { root, refresh };
}

export function createPersonalMixer(media, call, fill, visible) {
  const root = el('div', 'personal-mixer');
  const voice = preference('voice-volume', 'Voice', fill);
  const people = peopleControls(media, call, fill);
  const stream = streamControls(media, call, fill);
  const soundboard = preference('soundboard-volume', 'Soundboard', fill);
  const cues = preference('cue-volume', 'Notifications', fill);
  const source = document.getElementById('prefs-sounds');
  const off = el('div', 'mix-header');
  const saved = el('span');
  const enable = action('Turn on', () => {
    if (!source.checked) {
      source.checked = true;
      source.dispatchEvent(new Event('input', { bubbles: true }));
    }
    cues.input.focus({ preventScroll:true });
  });
  enable.setAttribute('aria-label', 'Turn on notification sounds');
  off.append(saved, enable);
  root.append(voice.row, people.root, stream.root, off, cues.row, soundboard.row);

  function refreshLevels() {
    for (const level of [voice, cues, soundboard]) level.refresh();
    off.hidden = source.checked;
    cues.row.hidden = !source.checked;
    saved.textContent = 'Notifications · Off · ' + cues.input.value + '% saved';
    stream.refresh();
  }
  function refresh() {
    refreshLevels();
    people.refresh();
  }
  return {
    root, refresh, first:voice.input,
    levels() { if (visible()) refreshLevels(); },
    stream() { if (visible()) stream.refresh(); },
    people() { if (visible()) people.refresh(); },
    speaking() { if (visible()) people.speaking(); },
  };
}
