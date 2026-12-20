// R20 preview. Run after suggestions have had a chance to handle Return.
function composeKeyAction(event, variant, touch) {
  if (event.defaultPrevented || event.key !== 'Enter') return;
  const action = editKeyAction(event, variant, touch);
  return action === 'save' ? 'send' : action;
}
function composeKeyLabel(field, variant, touch) {
  field.removeAttribute('enterkeyhint');
  if (touch && variant !== 'A') field.enterKeyHint = variant === 'C' ? 'send' : 'enter';
}
