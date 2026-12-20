// Prototype only. All actions run on synthetic file metadata.
function fileRecoveryExample(root, variant, files, canEdit = true) {
  const make = (kind, cls, label = '') => {
    const el = document.createElement(kind);
    el.className = cls;
    el.textContent = label;
    return el;
  };
  const button = (label, run) => {
    const b = make('button', '', label);
    b.type = 'button';
    b.dataset.demoAction = label;
    b.onclick = run;
    return b;
  };
  root.className = 'file-trial';
  root.replaceChildren();
  const note = make('div', 'file-note');
  note.setAttribute('role', 'status');
  const group = make('div', 'group');
  const count = files.length;
  const title = count === 1 ? '1 file' : count + ' files';
  const edit = variant === 'C' && canEdit;
  const direct = variant === 'A';
  if (!direct) {
    const summary = make('div', 'intro', count === 1 ? files[0].name : title + ' attached');
    const label = edit ? 'Edit a copy' : count === 1 ? 'Save file…' : 'Save files…';
    const toggle = button(label, () => {
      group.hidden = !group.hidden;
      toggle.textContent = group.hidden ? label : edit ? 'Close copy' : 'Hide files';
      toggle.setAttribute('aria-expanded', String(!group.hidden));
      note.textContent = '';
    });
    toggle.className = 'file-toggle';
    toggle.setAttribute('aria-expanded', 'false');
    group.hidden = true;
    root.append(summary, toggle);
  }
  if (edit) {
    group.classList.add('editor');
    group.append(make('strong', '', 'Working copy'), make('div', 'intro', 'The original stays in Unsent. Your chat draft stays open.'));
  }
  const lines = files.map(({name, size, limit}, i) => {
    const line = make('div', 'file-line');
    const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    icon.setAttribute('class', 'file-icon');
    icon.setAttribute('aria-hidden', 'true');
    icon.setAttribute('viewBox', '0 0 24 24');
    icon.innerHTML = '<path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" d="M5 3h9l5 5v13H5z M14 3v6h5 M8 13h8 M8 17h5"/>';
    const info = make('div', 'file-info');
    const label = make('b', 'file-name');
    const dot = name.lastIndexOf('.');
    label.title = name;
    label.append(make('span', '', dot > 0 ? name.slice(0, dot) : name), make('span', 'ext', dot > 0 ? name.slice(dot) : ''));
    info.append(label, make('small', '', size));
    if (limit) info.append(make('span', 'over', 'Over ' + limit + ' limit'));
    const save = button('Save', () => { note.textContent = 'Preview only · Save a copy of ' + name; });
    save.setAttribute('aria-label', 'Save ' + name + ' · ' + size);
    line.append(icon, info, save);
    if (direct && i >= 3) line.hidden = true;
    group.append(line);
    if (edit) {
      const replace = button('Replace', () => { note.textContent = 'Preview only · Choose a replacement for ' + name; });
      replace.setAttribute('aria-label', 'Replace ' + name);
      replace.className = 'file-toggle';
      group.append(replace);
    }
    return line;
  });
  root.append(group);
  if (direct && count > 3) {
    const toggle = button('Show all ' + title, () => {
      const expand = lines[3].hidden;
      for (const line of lines.slice(3)) line.hidden = !expand;
      toggle.textContent = expand ? 'Show fewer files' : 'Show all ' + title;
      toggle.setAttribute('aria-expanded', String(expand));
    });
    toggle.className = 'file-toggle';
    toggle.setAttribute('aria-expanded', 'false');
    root.append(toggle);
  }
  root.append(note);
}
