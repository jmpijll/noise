// Standalone design trials. The example never sends a message or modifies storage.
function previewUnsentConfirmation(dialog, trigger, variant) {
  const item = trigger.closest('.unsent-item');
  const list = item.parentElement;
  const scroll = list.scrollTop;
  const send = trigger.textContent === 'Send text only';
  const count = item.querySelectorAll('.file-line').length;
  const files = count === 1 ? '1 file' : count + ' files';
  const label = send ? 'Send text only' : 'Discard';
  const title = send ? 'Send without attachments?' : 'Discard this message?';
  const detail = send
    ? 'Noise will send the text and remove ' + files + ' from Unsent.'
    : (count ? 'You’ll lose this message and ' + files + '.' : 'You’ll lose this message.') + ' This can’t be undone.';
  const make = (tag, cls, text = '') => {
    const node = document.createElement(tag);
    node.className = cls;
    node.textContent = text;
    return node;
  };
  const host = variant === 'A' ? make('dialog', 'confirm-example confirm-extra unsent-dialog') : dialog;
  const heading = make('h2', 'confirm-heading', title);
  const description = make('p', 'confirm-detail', detail);
  heading.id = 'trial-heading';
  description.id = 'trial-detail';
  const actions = make('div', 'confirm-buttons');
  const cancel = make('button', 'confirm-cancel', 'Cancel');
  const accept = make('button', send ? 'confirm-send' : 'confirm-drop', label);
  for (const b of [cancel, accept]) {
    b.type = 'button';
    b.dataset.demoAction = b.textContent;
    b.setAttribute('aria-describedby', description.id);
    actions.append(b);
  }
  const oldLabel = host.getAttribute('aria-labelledby');
  const prior = [...dialog.children];
  const rowActions = item.querySelector('.unsent-acts');
  const inline = make('div', 'confirm-inline');
  const content = make('div', 'confirm-content');
  const fileList = item.querySelector('.file-trial');
  const previous = fileList?.nextSibling;
  const spacer = make('div', 'file-spacer');
  if (variant === 'B') {
    for (const entry of list.children) entry.inert = entry !== item;
    dialog.querySelector('.dialog-actions').inert = true;
    rowActions.hidden = true;
    inline.setAttribute('role', 'group');
    inline.setAttribute('aria-labelledby', heading.id);
    inline.append(heading, description, actions);
    item.append(inline);
  } else {
    if (variant === 'C') for (const node of prior) node.hidden = true;
    const context = make('div', 'unsent-item');
    for (const selector of ['.unsent-head', '.unsent-body']) {
      const field = item.querySelector(selector);
      if (field && field.textContent) context.append(field.cloneNode(true));
    }
    if (fileList) {
      if (variant === 'A') {
        spacer.style.height = fileList.offsetHeight + 'px';
        fileList.before(spacer);
      }
      context.append(fileList);
    }
    content.append(context);
    host.append(heading, description, content, actions);
    host.setAttribute('aria-labelledby', heading.id);
    if (variant === 'A') {
      document.body.append(host);
      cancel.autofocus = true;
      host.showModal();
    }
  }
  function restore(event) {
    event?.preventDefault();
    host.removeEventListener('cancel', restore);
    if (variant === 'A') host.close();
    if (variant === 'B') {
      for (const entry of list.children) entry.inert = false;
      dialog.querySelector('.dialog-actions').inert = false;
      rowActions.hidden = false;
      inline.remove();
    } else {
      spacer.remove();
      if (fileList) item.insertBefore(fileList, previous);
      for (const node of [heading, description, content, actions]) node.remove();
      if (variant === 'A') host.remove();
      else {
        for (const node of prior) node.hidden = false;
        host.setAttribute('aria-labelledby', oldLabel);
      }
    }
    list.scrollTop = scroll;
    trigger.focus({preventScroll:true});
  }
  host.addEventListener('cancel', restore);
  cancel.onclick = restore;
  accept.onclick = () => {
    restore();
    const status = dialog.querySelector('.unsent-lead');
    status.textContent = 'Preview only · Nothing was sent or discarded.';
    status.setAttribute('role', 'status');
  };
  cancel.focus({preventScroll:true});
  if (variant === 'B') inline.scrollIntoView({block:'nearest'});
  // Prevent a repeated tap on the opener from confirming the new prompt.
  const opened = performance.now();
  accept.addEventListener('click', event => {
    if (event.detail && performance.now() - opened < 450) event.stopImmediatePropagation();
  }, true);
}
