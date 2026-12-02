# Noise Roadmap

## Design Principle

Maximum performance, highest audio/video quality, and lowest possible latency — with dynamic adaptive defaults.

## v1.3.1 — Released

### Stream Quality, UI Polish & Lightbox Parity

- [x] Fix WebRTC screen-share resolution & bitrate collapse (`maintain-resolution`, remove camera-mode `contentHint='motion'`, probe hardware AV1 at 1080p60, default 60 fps, SDP `x-google-start/min/max-bitrate` hints respecting host video budget)
- [x] Full-size clickable Image & GIF Lightbox with zoom (`50%–500%`), drag-to-pan, mouse wheel, keyboard shortcuts, and download/save on both Web and Windows Desktop (with animated GIF support)
- [x] Windows 11 DWM hardware-composited rounded corners and hairline borders for Settings, modals, and popovers (eliminating cut-off `Region` corners)
- [x] Zero-flash Settings tab switching (`WM_SETREDRAW` atomic layout + paint-before-resume) and glitch-free themed dropdowns
- [x] Web-parity rounded Server Menu & Add-Server popovers, borderless dark modals (`Invite`, `Rename`, `Prompt`), and fixed superseded banner layout
- [x] Native Windows Settings parity: `Emojis` and `Soundboard` management pages

## v1.3.0 — Released

### Audio, Video & Latency

- [x] Windows microphone capture fixes (default mic-on join, live mid-call mic switch, hardware AEC graceful raw fallback, monotonic WASAPI 48 kHz packet reframing)
- [x] Rotating privacy-safe desktop diagnostics log (`%LOCALAPPDATA%\Noise\logs\noise-desktop.log`)
- [x] Chrome 4K dynamic screen-share optimization (hardware AV1 via `mediaCapabilities.encodingInfo`, `maintain-framerate`, `contentHint: motion`, VP8 fallback, `VIDEO_IN_FLIGHT = 16`)
- [x] WebRTC Opus high-quality low-latency tuning (`useinbandfec=1`, low ptime for voice, 192 kbps stereo for game/soundboard audio)
- [x] Rust voice DSP (noise gate, soft-knee limiter, lightweight noise suppression)
- [x] Live stream stats overlay (FPS, resolution, codec, bitrate, RTT, packet loss)
- [x] Per-user audio volume control (0%–200% + mute, Web Audio GainNode boost & Rust mixer per-track gain)
- [x] Live speaking-activity rings & optional join/leave/mute sound cues

### Performance & Architecture

- [x] Persistent `noise-probe rpc` multiplexed daemon on Windows (eliminating per-RPC process spawn & TLS/QUIC handshake churn)
- [x] Real-time server push (SSE on Web, push frames on persistent native RPC) replacing 2.5s polling delay
- [x] Single active client enforcement across Web & Desktop with seamless "Switch here" takeover (auto-evicts prior media/voice sessions)
- [x] Windows call UI flicker elimination (non-blocking background refresh + double-buffered WinForms containers)
- [x] Per-Monitor V2 4K DPI scaling & dynamic `WM_DPICHANGED` handling on Windows
- [x] Auto-reconnect with exponential backoff for dropped media workers

### Social, Chat & Media

- [x] Member profile cards with custom `About me` bio, role badges, and join date
- [x] Direct Messages (1-on-1 private DM channels)
- [x] Message editing, deleting, replies, reactions, typing indicators, unread badges, and `@mention` alerts
- [x] Standard Emoji Picker + `:shortcode:` autocomplete + Custom Per-Server Emojis
- [x] GIFs (inline animated playback, GIF picker with favorites/upload & optional server-proxied search)
- [x] Per-Server Soundboard (no duration limit, streams 48 kHz Opus live into voice calls with dedicated volume control and Stop button)
- [x] Clickable links & rich media/image previews

### Windows Desktop Quality-of-Life

- [x] Global Push-to-Talk and Mute/Deafen hotkeys (works inside fullscreen games)
- [x] System tray icon, minimize-to-tray, and launch-on-startup toggle
- [x] In-app GitHub Releases update checker

## v1.4+ — Planned Future Milestones

- [ ] GPU-accelerated Windows UI renderer refresh (full native animated canvas for chat/reactions/GIFs) (`Large`)
- [ ] Mobile PWA / iOS & Android companion app (`Large`)
- [ ] Spatial / 3D positional audio and multi-track per-app capture enhancements (`Large`)
- [ ] End-to-end encrypted (E2EE) optional voice/DM rooms (`Large`)
