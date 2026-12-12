// Icons come from the single sprite in index.html (<symbol id="i-<name>">).
// icon('mic') → <svg class="i" aria-hidden="true"><use href="#i-mic"/></svg>.
// Stroke, colour and default size come from CSS (svg.i in client.css); pass
// a pixel size only where the surrounding rule does not size the icon.
const NS = 'http://www.w3.org/2000/svg';

export function icon(name, size = 0, className = '') {
  const svg = document.createElementNS(NS, 'svg');
  svg.setAttribute('class', className ? 'i ' + className : 'i');
  svg.setAttribute('aria-hidden', 'true');
  if (size) svg.style.width = svg.style.height = size + 'px';
  const use = document.createElementNS(NS, 'use');
  use.setAttribute('href', '#i-' + name);
  svg.append(use);
  return svg;
}

// Swap the symbol of an icon (or of the first icon inside a control).
export function setIcon(target, name) {
  const use = target?.localName === 'use' ? target : target?.querySelector('use');
  use?.setAttribute('href', '#i-' + name);
}
