// design: composer, keys, caption (W243). One selection and one native undo
// transaction, whether activated by a shortcut or by a toolbar button.
import { formattingEdit, parseMarkdown, safeHref } from './chat.mjs';
import { cssPx, el, followViewport, placePopup, visibleView } from './dom.mjs';
import { icon } from './icons.mjs';
import { isMobileDevice } from './mac-settings.mjs';
import { ariaKeys, comboFromEvent, composing, FORMATTING, inAppKey } from './shortcuts.mjs';

const composer = '#message, #thread-message, .inline-edit-form textarea';
const writable = field => field?.matches?.(composer) && !field.readOnly && !field.disabled && !field.closest('[inert]');
const marks = [
  ['Bold', '**', 'B'], ['Italic', '*', 'I'], ['Strikethrough', '~~', 'S'],
  ['Code', '\x60', 'codei'], ['Link', '', 'link'], ['Spoiler', '||', 'eye-off'],
];

function apply(field, edit) {
  if (!edit || !writable(field) || !field.isConnected) return;
  const { start, end, text, select } = edit;
  if (field.maxLength >= 0 && field.value.length - (end - start) + text.length > field.maxLength) return;
  field.focus({ preventScroll: true });
  if (document.activeElement !== field) return;
  const original = [field.selectionStart, field.selectionEnd, field.selectionDirection];
  field.setSelectionRange(start, end);
  let applied = false;
  try { applied = document.execCommand(text ? 'insertText' : 'delete', false, text); } catch {}
  if (!applied) field.setSelectionRange(...original);
  else if (select) field.setSelectionRange(start + select, end + select);
}

// Textarea selections have no DOM range. Lay out the same text at the
// field's content width so wrapping, backward selections and scrolling agree.
function selectionBox(field) {
  const box = field.getBoundingClientRect(), style = getComputedStyle(field);
  const mirror = el('div', 'format-measure', field.value);
  for (const key of ['font', 'lineHeight', 'letterSpacing', 'wordSpacing', 'tabSize', 'textAlign',
    'direction', 'whiteSpace', 'overflowWrap', 'wordBreak', 'padding']) mirror.style[key] = style[key];
  mirror.style.width = field.clientWidth + 'px';
  mirror.style.left = box.left + field.clientLeft - field.scrollLeft + 'px';
  mirror.style.top = box.top + field.clientTop - field.scrollTop + 'px';
  document.body.append(mirror);
  const range = document.createRange();
  range.setStart(mirror.firstChild, field.selectionStart);
  range.setEnd(mirror.firstChild, field.selectionEnd);
  const r = range.getBoundingClientRect();
  mirror.remove();
  const top = Math.max(box.top, r.top), bottom = Math.min(box.bottom, r.bottom);
  return top < bottom && { left: (r.left + r.right) / 2, top, bottom };
}

export function installFormatting() {
  const bar = el('div', 'hovbar format-bar');
  bar.hidden = true;
  bar.setAttribute('role', 'group');
  bar.setAttribute('aria-label', 'Format selection');
  const tools = el('div', 'format-tools'), link = el('form', 'format-link');
  const address = el('input'), confirm = el('button', 'hb');
  address.placeholder = 'Link address';
  address.setAttribute('aria-label', address.placeholder);
  address.autocomplete = 'off';
  address.spellcheck = false;
  address.required = true;
  address.oninput = () => address.setCustomValidity('');
  confirm.type = 'submit';
  confirm.title = 'Insert link';
  confirm.setAttribute('aria-label', confirm.title);
  confirm.append(icon('check', 0, 's'));
  link.append(address, confirm);
  link.hidden = true;
  bar.append(tools, link);
  document.body.append(bar);
  const coarse = matchMedia('(pointer: coarse)');
  let field, selected, frame, ime = false, touch = false;
  function hide() {
    bar.hidden = link.hidden = true;
    tools.hidden = false;
    address.value = '';
    address.setCustomValidity('');
    field = selected = null;
  }
  function position() {
    const view = visibleView(), edge = cssPx('--pop-edge', 8);
    const r = selectionBox(field);
    if (!r || r.bottom < view.top || r.top > view.top + view.height) return hide();
    bar.hidden = false;
    const w = bar.offsetWidth, h = bar.offsetHeight;
    const min = view.top + edge + (document.body.dataset.chrome === 'custom' ? cssPx('--caption-h', cssPx('--titlebar-h', 36)) : 0);
    const box = field.getBoundingClientRect();
    const above = Math.min(r.top - edge, r.top - box.top < h ? box.top : r.top) - h;
    const below = box.bottom + edge + h <= view.top + view.height - edge ? box.bottom : r.bottom;
    const y = above >= min ? above : Math.max(min, below + edge);
    if (y + h > view.top + view.height - edge || w + 2 * edge > view.width) return hide();
    placePopup(bar, { at: { x: r.left - w / 2, y } });
  }
  function sync() {
    frame = 0;
    const active = document.activeElement;
    if (ime || touch || coarse.matches || isMobileDevice()) return hide();
    if (!bar.contains(active)) {
      if (!writable(active)) return hide();
      if (field !== active || !link.hidden) hide();
      field = active;
    }
    if (!writable(field) || !field.isConnected || field.selectionStart === field.selectionEnd) return hide();
    if (selected && (selected.value !== field.value || selected.start !== field.selectionStart || selected.end !== field.selectionEnd)) return hide();
    position();
  }
  function schedule() { if (!frame) frame = requestAnimationFrame(sync); }
  for (const [label, mark, glyph] of marks) {
    const button = el('button', 'hb');
    button.type = 'button';
    button.title = label;
    button.setAttribute('aria-label', label);
    const shortcut = FORMATTING.find(action => action.mark === mark);
    if (shortcut) button.setAttribute('aria-keyshortcuts', ariaKeys(shortcut.keys));
    button.append(glyph.length === 1 ? glyph : icon(glyph, 0, 's'));
    button.onmousedown = e => e.preventDefault();
    button.onclick = () => {
      if (!writable(field) || field.selectionStart === field.selectionEnd) return hide();
      if (mark) {
        apply(field, formattingEdit(field.value, field.selectionStart, field.selectionEnd, mark));
        return schedule();
      }
      selected = { value: field.value, start: field.selectionStart, end: field.selectionEnd };
      tools.hidden = true;
      link.hidden = false;
      position();
      address.focus({ preventScroll: true });
    };
    tools.append(button);
  }
  link.onsubmit = e => {
    e.preventDefault();
    if (!selected || !field || field.value !== selected.value || field.selectionStart !== selected.start || field.selectionEnd !== selected.end) return hide();
    const { value, start, end } = selected;
    const typed = address.value.trim(), url = typed.includes('://') ? typed : 'https://' + typed;
    const text = '[' + value.slice(start, end) + '](' + url + ')';
    const nodes = parseMarkdown(text)[0]?.children, href = safeHref(url);
    if (!href || nodes?.length !== 1 || !nodes[0].named || nodes[0].href !== href) {
      address.setCustomValidity('Use a web address and a short selection without another address.');
      return address.reportValidity();
    }
    apply(field, { start, end, text, select: 1 });
    hide();
    schedule();
  };
  document.addEventListener('pointerdown', e => { touch = e.pointerType === 'touch'; if (touch) hide(); }, true);
  document.addEventListener('compositionstart', () => { ime = true; hide(); });
  document.addEventListener('compositionend', () => { ime = false; schedule(); });
  for (const type of ['selectionchange', 'select', 'focusin', 'focusout', 'input', 'scroll']) {
    document.addEventListener(type, e => { if (field || writable(e.target) || writable(document.activeElement)) schedule(); }, true);
  }
  coarse.addEventListener('change', schedule);
  followViewport(schedule);
  window.addEventListener('keydown', e => {
    if (e.defaultPrevented || composing(e)) return;
    if (bar.contains(e.target)) {
      // The floating controls live at the end of body. Continue Tab order
      // from the composer instead of jumping to the browser's own controls.
      if (e.key === 'Tab' && (e.shiftKey ? e.target === tools.firstChild || e.target === address
        : e.target === tools.lastChild || e.target === confirm)) {
        field?.focus({ preventScroll: true });
        if (e.shiftKey) e.preventDefault();
        hide();
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        field?.focus({ preventScroll: true });
        hide();
      }
      return;
    }
    const input = e.target;
    if (!writable(input) || document.activeElement !== input) return;
    if (e.key === 'Tab' && !e.shiftKey && field === input && !bar.hidden) {
      e.preventDefault();
      tools.firstChild.focus({ preventScroll: true });
      return;
    }
    if (!(e.shiftKey || e.ctrlKey || e.metaKey)) return;
    const combo = comboFromEvent(e).replace(/^(Ctrl|Meta)\+/, 'Mod+');
    const action = FORMATTING.find(x => x.keys === combo);
    if (!action || !inAppKey(e, { inFields: true })) return;
    const edit = formattingEdit(input.value, input.selectionStart, input.selectionEnd, action.mark);
    if (!edit && combo !== 'Mod+B' && combo !== 'Mod+I') return;
    e.preventDefault();
    if (!e.repeat) apply(input, edit);
  }, true);
}
