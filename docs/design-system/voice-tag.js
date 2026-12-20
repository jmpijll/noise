// V02 uses only synthetic preferences. The selected mode can change independently.
function previewVoiceTag(card, variant, startingMode, remembered) {
  card.querySelector('.join-options .tag')?.remove();
  if (variant === 'C' || (variant === 'B' && !remembered)) return;
  const tag = document.createElement('small');
  tag.className = 'tag';
  tag.textContent = variant === 'A' ? 'default' : 'Saved';
  if (variant === 'B') {
    const scope = document.createElement('span');
    scope.className = 'sr-only';
    scope.textContent = ' for this room on this device';
    tag.append(scope);
    tag.title = tag.textContent;
  }
  card.querySelectorAll('[role=radio]')[startingMode === 'listen' ? 1 : 0].append(tag);
}
