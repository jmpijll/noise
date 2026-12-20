// R19 preview. Pass the pointer type explicitly so a desktop can demonstrate touch.
function editKeyAction(event, variant, touch) {
  if (event.isComposing || event.keyCode === 229 || event.key === 'Process' || event.key === 'Unidentified') return;
  if (event.key === 'Escape') return 'cancel';
  if (event.key !== 'Enter') return;
  if (event.shiftKey || (touch && variant === 'B' && !event.ctrlKey && !event.metaKey)) return 'line';
  return 'save';
}
function editKeyLabel(field, variant, touch) {
  field.removeAttribute('enterkeyhint');
  if (touch && variant !== 'A') field.enterKeyHint = variant === 'C' ? 'done' : 'enter';
}
