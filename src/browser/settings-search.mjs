// Settings search (UX work package 10). A static index of every setting the
// full-screen Settings offers: where it lives (page), what to focus (the id of
// its control), its name, and the words someone might type for what it does
// ("echo", "bitrate", "push to talk"). No DOM here: settings.mjs filters the
// list by page visibility (rank) and renders the matches.

// [page, control id, name, words people use for it]
import { rebindable } from './shortcuts.mjs';

const ENTRIES = [
  ...rebindable().map(s => ['keybinds', 'binding-' + s.id, s.label + ' shortcut', 'keybind record hotkey']),
  ['profile', 'profile-name', 'Account', 'profile account and devices nickname'],
  ['media', 'prefs-input', 'Voice & video', 'voice and audio voice and video microphone speaker'],
  ['desktop', 'diag-copy', 'App & support', 'app and support diagnostics'],
  ['members', 'members-list', 'People', 'members moderation'],
  ['overview', 'server-name-input', 'Overview', 'name icon'],
  ['profile', 'noise-id-card', 'Noise ID', 'link unlink confirm copy full identity nickname windows mac direct messages'],
  ['connection', 'account-refresh', 'Refresh account', 'sync devices membership'],
  ['connection', 'connection-host', 'Server address', 'host url connection domain'],
  ['connection', 'pw-new', 'New password', 'password change security login'],
  ['connection', 'pw-confirm', 'Confirm new password', 'change password'],
  ['profile', 'profile-default', 'Default avatar', 'restore image'],
  ['media', 'more-voice', 'Advanced', 'levels microphone options'],
  ['media', 'prefs-sens', 'Sensitivity mode', 'automatic manual gate'],
  ['media', 'choose-output', 'Choose another speaker', 'output device picker'],
  ['desktop', 'desktop-advanced', 'Advanced', 'app and support developer'],
  ['connection', 'account-advanced', 'Advanced', 'account devices server alias'],
  ['appearance', 'appearance-advanced', 'Advanced', 'appearance'],
  ['notif', 'notification-advanced', 'Advanced', 'notifications'],
  ['server', 'channel-advanced', 'Advanced', 'channels'],
  ['desktop', 'watch-native-gpu', 'NVIDIA hardware playback', 'native gpu playback stream watch nvdec nvidia av1 hevc h265 h264 vp8 vp9 decoder acceleration'],
  ['desktop', 'share-hdr', 'Share in HDR', 'stream screen high dynamic range 10-bit av1 color colour'],
  ['desktop', 'share-native-gpu', 'Native GPU capture', 'stream nvenc av1 hevc h265 h264 acceleration'],
  ['keybinds', 'mac-mute-scope', 'Global mute', 'mac shortcut scope any app during calls hotkey'],
  ['keybinds', 'mac-deafen-scope', 'Global deafen', 'mac shortcut scope any app during calls hotkey'],
  ['keybinds', 'mac-ptt-scope', 'Global push-to-talk', 'mac shortcut scope any app during calls hotkey ptt'],
  ['keybinds', 'kb-ptt-global', 'Global push-to-talk key', 'windows mouse capture'],
  ['appearance', 'settings-create-theme', 'New theme', 'custom colors colours name starting palette canvas accent save'],
  ['appearance', 'settings-edit-theme', 'Edit theme', 'custom colors colours name starting palette canvas accent delete remove save'],
  ['overview', 'server-icon-remove', 'Remove server icon', 'default image'],
  ['server', 'channel-kind', 'Channel type', 'text voice'],
  ['server', 'channel-section', 'New channel section', 'category'],
  ['server', 'channel-private', 'Private channel', 'access visibility'],
  ['server', 'channel-choose', 'New channel icon', 'choose image'],
  ['server', 'channel-image-default', 'Default new channel icon', 'restore image'],
  ['server', 'manage-section', 'Move channel', 'change section'],
  ['server', 'manage-choose', 'Change channel icon', 'image picture'],
  ['server', 'channel-default', 'Restore channel icon', 'default image'],
  ['access', 'role-advanced', 'Role permissions', 'edit permissions hierarchy order administrator'],
  ['access', 'role-members', 'Member roles', 'assign revoke give take'],
  ['server', 'manage-permissions', 'Channel permissions', 'private overrides access grant revoke'],
  ['emojis', 'emoji-choose', 'Emoji image', 'upload gif png'],
  ['emojis', 'sb-upload-emoji', 'Soundboard clip emoji', 'icon'],
  ['emojis', 'sb-choose', 'Soundboard audio file', 'upload clip'],
  ['profile', 'profile-name', 'Nickname', 'name display server name'],
  ['profile', 'profile-choose', 'Avatar', 'picture image photo portrait'],
  ['profile', 'profile-bio', 'About me', 'bio profile note'],
  ['connection', 'connection-alias', 'Server name on this device', 'alias rename label'],
  ['connection', 'pw-current', 'Change password', 'password security sign out other devices'],
  ['connection', 'create-account', 'Create an account', 'username password keep membership register guest'],
  ['connection', 'logout', 'Sign out of this server', 'logout signout log out disconnect leave'],
  ['media', 'prefs-input', 'Microphone', 'input device mic'],
  ['media', 'settings-mic-test-btn', 'Test microphone', 'check mic level hear'],
  ['media', 'prefs-transmit', 'Input mode', 'voice activity push to talk ptt open mic transmit'],
  ['media', 'prefs-transmit', 'Push-to-talk', 'ptt push to talk hold key transmit'],
  ['media', 'prefs-meter', 'Sensitivity', 'threshold gate auto manual level meter noise gate'],
  ['media', 'prefs-ns', 'Noise suppression', 'noise background fans keyboard clicks denoise krisp'],
  ['media', 'prefs-echo', 'Echo cancellation', 'echo speakers headset feedback'],
  ['media', 'audio-output', 'Speaker', 'output headphones device playback'],
  ['media', 'play-test-sound', 'Test speaker', 'output headphones check play test sound'],
  ['media', 'prefs-quality', 'Voice quality', 'bitrate opus data saver studio kbps bandwidth'],
  ['media', 'prefs-agc', 'Automatic gain control', 'agc auto gain level volume'],
  ['media', 'prefs-duck', 'Lower other apps while people talk', 'duck ducking attenuate game music windows'],
  ['media', 'prefs-stream-duck', 'Lower stream audio while people talk', 'duck ducking stream game audio quieter suppress attenuate'],
  ['media', 'prefs-gain', 'Microphone volume', 'gain loudness boost'],
  ['media', 'voice-volume', 'Voice volume', 'playback loudness people'],
  ['media', 'soundboard-volume', 'Soundboard volume', 'clips loudness'],
  ['media', 'match-output', 'Same headset', 'keep separate output reconnect match'],
  ['media', 'restore-output', 'Restore on reconnect', 'headset headphones device setup profile'],
  ['media', 'manage-setups', 'Saved setups', 'manage forget disconnected headsets headphones profiles'],
  ['media', 'allow-previews', 'Still previews of my streams', 'preview thumbnail stills'],
  ['stream', 'share-resolution', 'Resolution', 'streaming quality size 1080p 1440p 4k 720p'],
  ['stream', 'share-fps', 'Frame rate', 'fps smooth 30 60 120'],
  ['stream', 'share-codec', 'Video codec', 'av1 h264 h265 hevc vp9 vp8 encoder hardware'],
  ['stream', 'share-bitrate', 'Maximum bitrate', 'bitrate mbps cap bandwidth quality'],
  ['stream', 'stream-reports', 'Share stream diagnostics', 'telemetry performance fps metrics privacy health quality'],
  ['stream', 'share-audio', 'Include audio by default', 'sound share game audio source app tab'],
  ['stream', 'game-volume', 'Stream volume', 'streaming default stream volume game audio volume stream sound loudness'],
  ['keybinds', 'keybinds-page', 'Keybinds', 'shortcuts hotkeys keys push to talk mute deafen record'],
  ['notif', 'notif-phone', 'Phone notifications', 'push alerts mentions direct messages voice invites mobile background lock screen'],
  ['notif', 'notif-desktop', 'Desktop notifications', 'system alerts mentions background popup'],
  ['notif', 'prefs-sounds', 'Notification sounds', 'disable all silence audio cues'],
  ['notif', 'cue-volume', 'Sound volume', 'notification loudness audio'],
  ['notif', 'cue-style', 'Sound style', 'clear bell classic tone chime longer louder ring'],
  ['notif', 'entrance-sound', 'Entrance sound', 'voice join soundboard clip'],
  ['notif', 'prefs-chimes', 'Voice sounds', 'join leave mute chimes beep alerts disconnect reconnect push to talk'],
  ['notif', 'channel-notifications', 'Channel notifications', 'mute mentions all messages nothing bell level'],
  ['appearance', 'theme-library', 'Themes', 'theme dark light colour color accent custom gradient dusk ocean aurora afterglow'],
  ['appearance', 'density-options', 'Message density', 'compact comfy default spacing text size'],
  ['developer', 'share-details-on', 'Show sharing diagnostics', 'developer stream codec bandwidth bitrate viewer grants capture go live'],
  ['developer', 'statusline-on', 'Show connection stats', 'developer statusline status bar ping room footer hide diagnostics'],
  ['accessibility', 'shortcut-hints', 'Show keyboard shortcuts', 'hints keycaps labels'],
  ['accessibility', 'reduce-motion', 'Reduce motion', 'animations gradients animated avatars motion on effects'],
  ['appearance', 'chat-external-previews', 'External previews', 'automatic linked images GIFs video thumbnails chat links privacy IP address'],
  ['appearance', 'chat-live-rows', 'Stream activity in chat', 'went live was live stream announcements voice channel messages hide show'],
  ['notif', 'interaction-sounds', 'Interaction sounds', 'chime mute share invite copy link viewer live message mention'],
  ['desktop', 'desktop-overlay', 'In-game voice overlay', 'avatar speaking corner'],
  ['desktop', 'desktop-tray', 'Minimize to system tray on close', 'tray close background'],
  ['desktop', 'desktop-startup', 'Start at login', 'autostart login boot startup launch noise windows mac'],
  ['keybinds', 'desktop-hotkeys', 'Global hotkeys', 'mute deafen shortcut windows global hotkeys'],
  ['keybinds', 'desktop-ptt', 'Global push-to-talk', 'ptt push to talk hotkey windows'],
  ['desktop', 'desktop-permissions', 'Reset microphone and clipboard permissions', 'site privacy windows mic allow blocked'],
  ['desktop', 'desktop-check-updates', 'Check for updates', 'windows app upgrade version download'],
  ['desktop', 'mac-check-updates', 'Check for updates', 'mac app upgrade version restart'],
  ['desktop', 'app-update-review', 'Review update', 'check for updates upgrade version download skip restart later'],
  ['desktop', 'mac-get-link', 'Download Noise for Mac', 'mac app apple silicon install'],
  ['desktop', 'windows-get-link', 'Download Noise for Windows', 'windows app installer setup exe install app'],
  ['desktop', 'mac-mute-settings', 'Mute shortcut and scope', 'mac keyboard hotkey global background'],
  ['install', 'install-title', 'Install Noise', 'phone home screen pwa'],
  ['diag', 'diag-copy', 'Copy diagnostics', 'debug support report browser capabilities'],
  ['health', 'health-version', 'Server version', 'deployment uptime running image build'],
  ['health', 'health-metrics', 'Server activity', 'online now members in voice live streams viewers upload video payload budget source container server cpu ram memory'],
  ['health', 'health-history', 'Video history', 'chart show as table max time bandwidth payload'],
  ['health', 'health-streams', 'Stream diagnostics', 'transport relay queue viewer quality database waits client reports samples'],
  ['health', 'hl-update-title', 'Server updates', 'check for updates release notes save checkpoint latest running status'],
  ['health', 'health-steps', 'Update and recovery steps', 'copy script backup restore rollback'],
  ['health', 'hl-checks-title', 'Reachability', 'checks endpoint ask a member to test send request'],
  ['health', 'hl-backup-title', 'Data & backups', 'volume writable space storage how to back up export copy commands'],
  ['health', 'health-content', 'Overview', 'overview and health status checks reachability update backup checkpoint cpu memory bandwidth'],
  ['overview', 'server-name-input', 'Server name', 'rename title'],
  ['overview', 'server-icon-choose', 'Server icon', 'picture logo image'],
  ['server', 'channel-create-name', 'Create a channel', 'new text voice private'],
  ['server', 'manage-channel', 'Manage a channel', 'topic icon move rename section'],
  ['server', 'manage-topic', 'Channel topic', 'description header'],
  ['server', 'section-name', 'Sections', 'category group create'],
  ['access', 'role-create-name', 'Create role', 'new role name'],
  ['access', 'role-name-input', 'Role name', 'rename edit move up down delete reorder'],
  ['access', 'role-color', 'Role colour', 'color custom remove clear'],
  ['access', 'roles-editor', 'Roles & permissions', 'roles and permissions create role permission private access grant'],
  ['members', 'members-list', 'Members', 'people roster rank moderator kick ban'],
  ['bans', 'bans-editor', 'Bans', 'banned unban kick block'],
  ['invites', 'invite-management', 'Invites', 'invite link join code revoke active uses expiration creator'],
  ['emojis', 'emoji-upload-name', 'Custom emoji', 'emoji upload shortcode'],
  ['emojis', 'sb-upload-name', 'Server soundboard', 'clip sound upload audio'],
];

// Reuse the labels on the live switches. Scoping these entries to the
// runtime keeps the pure search module independent of host and media code.
export const diagnosticId = label => 'fact-' + label.toLowerCase().replace(/ +/g, '-');
export function settingsIndex({ cueGroups, permissions, diagnostics, owner }) {
  const entries = [...SEARCH_ENTRIES];
  const add = (page, target, label, keys) => entries.push({page, target, label, keys, order: entries.length});
  for (const [group, cues] of Object.entries(cueGroups)) {
    const name = group === 'chimes' ? 'voice' : 'interaction';
    for (const [id, label] of Object.entries(cues)) add('notif', 'cue-' + id, label, name + ' notification sound play preview cue');
  }
  for (const [key, [label, hint]] of Object.entries(permissions)) add('access', 'role-permission-' + key, label, 'role permission ' + hint);
  for (const [label, keys] of diagnostics) add('diag', diagnosticId(label), label, 'diagnostics ' + keys);
  if (owner) add('members', 'members-list', 'Reset member password', 'recovery issue reset code account');
  return entries;
}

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
