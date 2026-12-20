// Prototype only. The command and the Join button on a member invite
// use the same decision. No microphone, storage or host access.
function previewVoiceEntry(variant, general, saved, state = 'idle') {
  if (state === 'unavailable') return 'unavailable';
  if (state === 'here') return 'already';
  const mode = saved || general;
  if (state === 'switch') return 'switch-' + mode;
  if (mode === 'setup') return 'ask-setup';
  if (variant !== 'A' && mode === 'listen') return 'join-listen';
  if (variant === 'C' && saved === 'mic' && general === 'mic') return 'join-mic';
  return 'ask-' + mode;
}
