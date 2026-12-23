// Settings search (UX work package 10). A static index of every setting the
// full-screen Settings offers: where it lives (page), what to focus (the id of
// its control), its name, and the words someone might type for what it does
// ("echo", "bitrate", "push to talk"). No DOM here: settings.mjs filters the
// list by page visibility (rank) and renders the matches.

// [page, control id, name, words people use for it]
import { rebindable } from './shortcuts.mjs';

const ENTRIES = [
  ...rebindable().map(s => ['keybinds', 'binding-' + s.id, s.label + ' shortcut', 'keybind record hotkey']),
  ['profile', 'profile-default', 'Default avatar', 'restore image'],
  ['media', 'more-voice', 'Advanced', 'levels and joining microphone options'],
  ['media', 'prefs-sens', 'Sensitivity mode', 'automatic manual gate'],
  ['media', 'choose-output', 'Choose another output', 'speaker device picker'],
  ['desktop', 'watch-native-gpu', 'Native GPU playback', 'stream watch nvdec nvidia av1 hevc h265 h264 vp8 vp9 decoder acceleration'],
  ['desktop', 'share-native-gpu', 'Native GPU capture', 'stream nvenc av1 hevc h265 h264 acceleration'],
  ['desktop', 'desktop-ptt-key', 'Global push-to-talk key', 'windows mouse capture'],
  ['appearance', 'settings-create-theme', 'New theme', 'custom colors'],
  ['appearance', 'settings-edit-theme', 'Edit theme', 'custom colors'],
  ['overview', 'server-icon-remove', 'Remove server icon', 'default image'],
  ['server', 'channel-kind', 'Channel type', 'text voice'],
  ['server', 'channel-section', 'New channel section', 'category'],
  ['server', 'channel-private', 'Private channel', 'access visibility'],
  ['server', 'channel-choose', 'New channel icon', 'choose image'],
  ['server', 'channel-image-default', 'Default new channel icon', 'restore image'],
  ['server', 'manage-section', 'Move channel', 'change section'],
  ['server', 'manage-choose', 'Change channel icon', 'image picture'],
  ['server', 'channel-default', 'Restore channel icon', 'default image'],
  ['access', 'roles-editor', 'Role permissions', 'edit permissions hierarchy order administrator'],
  ['access', 'roles-editor', 'Member roles', 'assign revoke give take'],
  ['server', 'manage-permissions', 'Channel permissions', 'private overrides access grant revoke'],
  ['emojis', 'emoji-upload-file', 'Emoji image', 'upload gif png'],
  ['emojis', 'sb-upload-emoji', 'Soundboard clip emoji', 'icon'],
  ['emojis', 'sb-upload-file', 'Soundboard audio file', 'upload clip'],
  ['profile', 'profile-name', 'Nickname', 'name display server name'],
  ['profile', 'profile-choose', 'Avatar', 'picture image photo portrait'],
  ['profile', 'profile-bio', 'About me', 'bio profile note'],
  ['connection', 'connection-alias', 'Server name on this device', 'alias rename label'],
  ['connection', 'pw-current', 'Change password', 'password security sign out other devices'],
  ['connection', 'create-account', 'Create an account', 'username password keep membership register guest'],
  ['connection', 'logout', 'Sign out of this server', 'log out disconnect leave'],
  ['media', 'prefs-input', 'Microphone', 'input device mic'],
  ['media', 'settings-mic-test-btn', 'Test microphone', 'check mic level hear'],
  ['media', 'prefs-transmit', 'Input mode', 'voice activity push to talk ptt open mic transmit'],
  ['media', 'prefs-transmit', 'Push to talk', 'ptt hold key transmit'],
  ['media', 'prefs-meter', 'Sensitivity', 'threshold gate auto manual level meter noise gate'],
  ['media', 'prefs-ns', 'Noise suppression', 'noise background fans keyboard clicks denoise krisp'],
  ['media', 'prefs-echo', 'Echo cancellation', 'echo speakers headset feedback'],
  ['media', 'audio-output', 'Output', 'speaker headphones device playback'],
  ['media', 'play-test-sound', 'Test output', 'speaker headphones check play test sound'],
  ['media', 'prefs-quality', 'Voice quality', 'bitrate opus data saver studio kbps bandwidth'],
  ['media', 'prefs-agc', 'Automatic gain control', 'agc auto gain level volume'],
  ['media', 'prefs-duck', 'Lower other apps while people talk', 'duck ducking attenuate game music windows'],
  ['media', 'prefs-stream-duck', 'Lower stream audio while people talk', 'duck ducking stream game audio quieter suppress attenuate'],
  ['media', 'prefs-gain', 'Microphone volume', 'gain loudness boost'],
  ['media', 'voice-volume', 'Voice volume', 'playback loudness people'],
  ['media', 'soundboard-volume', 'Soundboard volume', 'clips loudness'],
  ['media', 'restore-output', 'Restore on reconnect', 'headset headphones device setup profile'],
  ['media', 'manage-setups', 'Saved setups', 'manage forget disconnected headsets headphones profiles'],
  ['media', 'join-mode', 'When joining voice', 'listen only join setup check devices ask before using mic use microphone'],
  ['media', 'allow-previews', 'Still previews of my streams', 'preview thumbnail stills'],
  ['stream', 'share-resolution', 'Resolution', 'quality size 1080p 1440p 4k 720p'],
  ['stream', 'share-fps', 'Frame rate', 'fps smooth 30 60 120'],
  ['stream', 'share-codec', 'Video codec', 'av1 h264 h265 hevc vp9 vp8 encoder hardware'],
  ['stream', 'share-bitrate', 'Maximum bitrate', 'bitrate mbps cap bandwidth quality'],
  ['stream', 'stream-reports', 'Share stream diagnostics', 'telemetry performance fps metrics privacy health quality'],
  ['stream', 'share-audio', 'Include audio by default', 'sound share game audio source app tab'],
  ['stream', 'game-volume', 'Default stream volume', 'game audio volume stream sound loudness'],
  ['keybinds', 'keybinds-page', 'Keybinds', 'shortcuts hotkeys keys push to talk mute deafen record'],
  ['notif', 'notif-desktop', 'Desktop notifications', 'system alerts mentions background popup'],
  ['notif', 'prefs-sounds', 'Notification sounds', 'disable all silence audio cues'],
  ['notif', 'cue-volume', 'Sound volume', 'notification loudness audio'],
  ['notif', 'cue-style', 'Sound style', 'clear bell classic tone chime longer louder ring'],
  ['notif', 'entrance-sound', 'Entrance sound', 'voice join soundboard clip'],
  ['notif', 'prefs-chimes', 'Voice sounds', 'join leave mute chimes beep alerts disconnect reconnect push to talk'],
  ['notif', 'channel-notifications', 'Channel notifications', 'mute mentions all messages nothing bell level'],
  ['appearance', 'theme-library', 'Themes', 'theme dark light colour color accent custom gradient dusk ocean aurora afterglow'],
  ['appearance', 'density-options', 'Message density', 'compact comfy default spacing text size'],
  ['developer', 'share-details-on', 'Show sharing diagnostics', 'stream codec bandwidth bitrate viewer grants capture go live'],
  ['developer', 'statusline-on', 'Show connection stats', 'statusline status bar ping room footer hide diagnostics'],
  ['accessibility', 'shortcut-hints', 'Show keyboard shortcuts', 'hints keycaps labels'],
  ['accessibility', 'reduce-motion', 'Reduce motion', 'animations gradients animated avatars'],
  ['appearance', 'motion-on', 'Animations', 'motion gradient themes'],
  ['appearance', 'chat-external-previews', 'External previews', 'automatic linked images GIFs video thumbnails chat links privacy IP address'],
  ['appearance', 'chat-live-rows', 'Stream activity in chat', 'went live was live stream announcements voice channel messages hide show'],
  ['notif', 'interaction-sounds', 'Interaction sounds', 'chime mute share invite copy link viewer live message mention'],
  ['desktop', 'desktop-overlay', 'In-game voice overlay', 'avatar speaking corner'],
  ['desktop', 'desktop-tray', 'Minimize to system tray on close', 'tray close background'],
  ['desktop', 'desktop-startup', 'Launch Noise on Windows startup', 'autostart login boot'],
  ['desktop', 'desktop-hotkeys', 'Global hotkeys', 'mute deafen shortcut windows'],
  ['desktop', 'desktop-ptt', 'Global push to talk', 'ptt hotkey windows'],
  ['desktop', 'desktop-check-updates', 'Check for updates', 'upgrade version download'],
  ['desktop', 'mac-check-updates', 'Check for updates', 'upgrade version mac restart'],
  ['desktop', 'mac-get-link', 'Download Noise for Mac', 'apple silicon install'],
  ['desktop', 'mac-mute-settings', 'Mute shortcut and scope', 'mac keyboard hotkey global background'],
  ['install', 'install-title', 'Install Noise', 'phone home screen pwa'],
  ['diag', 'diag-copy', 'Copy diagnostics', 'debug support report browser capabilities'],
  ['health', 'health-content', 'Overview & health', 'status checks reachability update backup checkpoint cpu memory bandwidth'],
  ['overview', 'server-name-input', 'Server name', 'rename title'],
  ['overview', 'server-icon-choose', 'Server icon', 'picture logo image'],
  ['server', 'channel-create-name', 'Create a channel', 'new text voice private'],
  ['server', 'manage-channel', 'Manage a channel', 'topic icon move rename section'],
  ['server', 'manage-topic', 'Channel topic', 'description header'],
  ['server', 'section-name', 'Sections', 'category group create'],
  ['access', 'roles-editor', 'Roles', 'create role permission private access grant'],
  ['members', 'members-list', 'Members', 'people roster rank moderator kick ban'],
  ['bans', 'bans-editor', 'Bans', 'banned unban kick block'],
  ['invites', 'invite-management', 'Invites', 'invite link join code'],
  ['emojis', 'emoji-upload-name', 'Custom emojis', 'emoji upload shortcode'],
  ['emojis', 'sb-upload-name', 'Server soundboard', 'clip sound upload audio'],
];

export const SEARCH_ENTRIES = ENTRIES.map(([page, target, label, keys], order) => ({ page, target, label, keys, order }));

const fold = (s) => String(s).toLowerCase().normalize('NFKD').replace(/[̀-ͯ]/g, '').replace(/[^a-z0-9 ]+/g, ' ').replace(/\s+/g, ' ').trim();

// The entries that match `query`, best first. `visible(page)` filters by what
// this person can open (rank, Windows app). A query matches when every word
// of it begins a word of the name or its intent words.
export function searchSettings(query, { visible = () => true, entries = SEARCH_ENTRIES, limit = 12 } = {}) {
  const words = fold(query).split(' ').filter(Boolean);
  if (!words.length) return [];
  const scored = [];
  for (const entry of entries) {
    if (!visible(entry.page, entry.target)) continue;
    const name = fold(entry.label);
    const nameWords = name.split(' ');
    const keyWords = fold(entry.keys).split(' ');
    let score = 0;
    let ok = true;
    for (const word of words) {
      if (name === word) score += 100;
      else if (name.startsWith(word)) score += 80;
      else if (nameWords.some((w) => w.startsWith(word))) score += 60;
      else if (keyWords.some((w) => w.startsWith(word))) score += 40;
      else if (name.includes(word)) score += 20;
      else { ok = false; break; }
    }
    // A whole multi-word phrase ("push to talk") scores for the entry that has it.
    const phrase = words.join(' ');
    if (ok && words.length > 1 && (name.includes(phrase) || fold(entry.keys).includes(phrase))) score += 30;
    if (name === phrase) score += 100;
    if (ok) scored.push({ ...entry, score });
  }
  scored.sort((a, b) => b.score - a.score || a.order - b.order);
  return scored.slice(0, limit);
}
