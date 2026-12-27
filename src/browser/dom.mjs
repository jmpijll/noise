// DOM helpers shared by the client modules.
import { icon } from './icons.mjs';
//
// One-node builders in two argument orders, each in two flavours that differ
// only in which text they skip: the plain ones set any text but null and
// undefined, the `…If` ones only a truthy text (so 0 and '' leave the node
// empty). Modules import them under their old local names.

// The button sits beside its label, never inside it. The caller owns the
// layout and can retain the open state when rebuilding a settings row.
export function settingInfo(title, help) {
  const button = el('button', 'setting-info');
  button.type = 'button';
  button.setAttribute('aria-label', 'About ' + title.textContent.trim());
  button.setAttribute('aria-controls', help.id);
  button.append(icon('details', 16));
  const expand = value => {
    help.hidden = !value;
    button.setAttribute('aria-expanded', String(value));
    if (value) button.setAttribute('aria-describedby', help.id);
    else button.removeAttribute('aria-describedby');
  };
  expand(false);
  return { button, expand };
}

/** el('li', 'row', 'Text'): class, then text; text unless null. */
export function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text != null) node.textContent = text;
  return node;
}

/** As el, but a falsy text is skipped. */
export function elIf(tag, className = '', text = '') {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text) node.textContent = text;
  return node;
}

/** textEl('li', 'Text', 'row'): text, then class; text unless null. */
export function textEl(tag, text, className) {
  const node = document.createElement(tag);
  if (text != null) node.textContent = text;
  if (className) node.className = className;
  return node;
}

/** As textEl, but a falsy text is skipped. */
export function textElIf(tag, text = '', className = '') {
  const node = document.createElement(tag);
  if (text) node.textContent = text;
  if (className) node.className = className;
  return node;
}

/** A date and time in the reader's locale, without seconds. */
export const dateTime = (ms) => new Date(ms).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });

/** A key cap: <span class="kbd">Ctrl</span>. */
export const kbd = (text) => el('span', 'kbd', text);

// Dynamic controls use the same attributes as the static buttons so
// themes.js can repaint their titles immediately when hints are toggled.
export function hintTitle(control, title, key) {
  control.dataset.hintTitle = title;
  control.dataset.hintKey = key;
  control.title = document.body.dataset.shortcutHints === 'on' ? title + ' (' + key + ')' : title;
}

/** Grow a text box with its text where `field-sizing: content` is missing
 *  (Firefox, older Safari). Its CSS min-height and max-height still hold. */
export function growText(field) {
  if (!field || CSS.supports('field-sizing', 'content')) return;
  const text = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value');
  let width = 0;
  const fit = () => {
    const box = field.parentElement;
    if (!box || !field.offsetWidth) return;
    // Hold the box, so measuring can't move the list beside it.
    const held = box.style.minHeight;
    box.style.minHeight = box.offsetHeight + 'px';
    field.style.height = '0';
    field.style.height = field.scrollHeight + field.offsetHeight - field.clientHeight + 'px';
    box.style.minHeight = held;
  };
  Object.defineProperty(field, 'value', {
    configurable: true,
    get() { return text.get.call(this); },
    set(value) { text.set.call(this, value); fit(); },
  });
  field.addEventListener('input', fit);
  new ResizeObserver(() => {
    if (field.offsetWidth === width) return;
    width = field.offsetWidth;
    fit();
  }).observe(field);
}

// ------------------------------------------------------------ popovers
/** A length token from :root (--pop-edge, --pop-gap) in pixels. */
export const cssPx = (name, fallback) => parseFloat(getComputedStyle(document.documentElement).getPropertyValue(name)) || fallback;

/** The part of the page in view (the visual viewport: a pinch zoom or an
 *  on-screen keyboard makes it smaller than the window). */
export function visibleView() {
  const vv = window.visualViewport;
  return vv ? { left: vv.offsetLeft, top: vv.offsetTop, width: vv.width, height: vv.height }
    : { left: 0, top: 0, width: window.innerWidth, height: window.innerHeight };
}

/** Places popover `el` inside the visible view, `edge` from its sides:
 *  - `at` ({ x, y }): its top left corner on the point;
 *  - side 'below-right': under `anchor` (a DOMRect), right edges lined up,
 *    above it when only there it fits;
 *  - side 'above-left': over `anchor`, left edges lined up, below it when
 *    only there it fits; without an anchor, the view's bottom left corner.
 *  capHeight: no taller than the view (it scrolls). */
export function placePopup(el, { anchor = null, at = null, side = 'below-right', capHeight = false,
  edge = cssPx('--pop-edge', 8), gap = cssPx('--pop-gap', 6) } = {}) {
  const view = visibleView();
  if (capHeight) el.style.maxHeight = Math.max(0, Math.floor(view.height - 2 * edge)) + 'px';
  const w = el.offsetWidth, h = el.offsetHeight, bottom = view.top + view.height - edge;
  let left, top;
  if (at) {
    left = at.x;
    top = at.y;
  } else if (side === 'below-right') {
    left = anchor.right - w;
    top = anchor.bottom + gap;
    if (top + h > bottom && anchor.top - gap - h >= view.top + edge) top = anchor.top - gap - h;
  } else if (anchor) {
    left = anchor.left;
    top = anchor.top - gap - h;
    if (top < view.top + edge && anchor.bottom + gap + h <= bottom) top = anchor.bottom + gap;
  } else {
    left = edge;
    top = bottom - h;
  }
  el.style.left = Math.max(view.left + edge, Math.min(left, view.left + view.width - w - edge)) + 'px';
  el.style.top = Math.max(view.top + edge, Math.min(top, bottom - h)) + 'px';
}

/** Runs `place` when the window or the visual viewport resizes or scrolls,
 *  until `signal` (if any) aborts. */
export function followViewport(place, signal) {
  for (const [target, type] of [[window, 'resize'], [window.visualViewport, 'resize'], [window.visualViewport, 'scroll']]) {
    target?.addEventListener(type, place, signal ? { signal } : undefined);
  }
}
