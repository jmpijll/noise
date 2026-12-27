# Noise Roadmap

## Design Principle

Maximum performance, highest audio/video quality, and lowest possible latency — with dynamic adaptive defaults.

## Noise 2.x release plan

**The 2.4.0-rc.1 public playtest asks for fewer clicks and brings Windows, Mac, browser and phone to the same features.** The Apple Silicon client arrived in 2.3.0. [Explore the 32 Mac decisions](docs/design-system/quickfire/mac.html) or [compare the M4 codec measurements](docs/benchmarks/macos-codecs.md). Each minor release has room for at most two features. If one needs the whole release, move the other to a later minor. The sequence below is provisional. Keep fixing the current stable line while the next minor is in development.

### 2.1.0 · Foundations

1. **Simpler controls.** Make everyday actions easier to find in Voice & audio, joining a call and sharing a game. Keep warnings, permissions and recovery actions visible. Measure steps, mistakes and keyboard access against [2.0.0](https://github.com/jmpijll/noise/tree/v2.0.0).
2. **Smart device profiles.** Remember a working input, output and processing preferences locally. Make switching between a headset and desk speakers predictable. Handle missing devices, denied permission, renamed hardware and reconnects. A device change must never unmute someone, start capture or override Listen only. Prepare for camera preferences when camera support ships.

#### 2.1 implementation checklist

The [design spec](docs/design-system/decisions.md#21--settings-and-device-profiles) records all 24 decisions. The [comparisons](docs/design-system/quickfire/foundations.html) retain the alternatives. Check each item after verifying it in the product.

- [x] **Settings and tests (W121–W122).** Move routine help behind accessible information buttons. Retain visible permissions, failure messages and recovery actions. Verify the two Test buttons by keyboard, touch and accessible name.
- [x] **Local profiles (W123–W125, W129–W132).** Share device discovery and routing interfaces across platforms. Exercise opt-in, restart, Undo, Forget, failed saves, two connected headsets and a new device with a familiar name. Confirm that shared listening levels stay unchanged.
- [ ] **Loss and recovery (W126–W128).** Unplug a headset mid-call, including with the old automatic mic fallback enabled. Confirm that playback under Noise's control pauses and the mic stays off. Reconnect headphones before the mic, undo the switch and return to system defaults. Test OS-controlled routing separately.
- [x] **Joining and switching rooms (W133–W138).** Check the displayed output against the actual route. Test missing inputs, denied permission, cancellation and a failed join. Save device defaults only on opt-in after joining. Verify from a second client that a private mic test is inaudible in the original room and that the caller stays muted.
- [ ] **Sharing (W139–W144).** Check preset labels and the Windows audio warning. With a viewer, follow a muted launcher into a game, switch again while the notice is open, and verify that stale actions cannot start audio. Verify game-only and all-PC sound separately. Test browser audio omission, cancellation, dismissal and source replacement.

All 24 decisions are implemented. The checks above cover synthetic devices, Chromium clients exchanging generated audio over WebRTC and a simulated Windows bridge. The two open items need [hardware checks](docs/testing.md) for headset routing and game capture. Run the [review and release checks](#required-at-every-step) throughout.

### 2.2.0 · Voice and personal mixer

The [design spec](docs/design-system/decisions.md#22--voice-and-personal-mixer) records W145–W162. Both features are implemented for this playtest. Automated checks use local hosts, synthetic audio and Chromium. Hardware listening tests are still open.

- [x] **Mic processing (W145, W158, W160, W162).** Group the three independent controls. Preview mic volume locally, apply it explicitly and report measured peak reduction. Check the real processor and its fallback with generated audio.
- [x] **Private comparison (W146, W154–W157, W159).** Check five-second capture, aligned replay, quiet takes, interruption, device loss and disposal. Verify from a second client that the meter, recording and replay stay private across all three entry points.
- [x] **Personal mixer (W147–W153, W161).** Check desktop and phone layouts, the eight-person search threshold, local levels, stream changes, restoring the default, speech lowering and re-enabling notification sounds.
- [ ] **Hardware verification.** Listen on real headsets and speakers, measure end-to-end delay and check for distortion. Unplug the headset during a test and during replay. Check the Windows app and a physical phone, including system-controlled routing.
- [ ] **Repeated voice joins.** Investigate connection timeouts when the mixer and device recovery scenarios run back to back on one test server. Both groups pass on fresh servers. Check whether rapid room switches in a normal session are affected.

### Planned minors

| Release | First feature | Second feature |
| --- | --- | --- |
| 2.2 · Voice | Improve local mic processing and compare supported effects on one private recording. | Mix voices, the audible stream’s game sound, notifications and soundboard clips. Lower stream audio during speech. |
| 2.3 · macOS | Ship a native Apple Silicon desktop client alongside Windows, with menu bar controls, notifications, shortcuts, protected credentials, packaging and updates. | Add native screen and app audio capture, hardware codecs and device handling. Verify permissions, game performance and recovery on real Macs. |
| 2.4 · Cameras | Add camera calls with preview, device selection, mirroring, quality and explicit privacy controls. | Support grids, active speaker, pinned people and cameras alongside game streams. |
| 2.5 · Streaming | Position, resize and style webcam overlays. Let viewers move or hide a camera independently of game video. | Remember per-game capture and audio choices, follow supported launcher transitions and start sharing with a deliberate shortcut. |
| 2.6 · Watch Together | Coordinate playback, queue, permissions, late joining, resync and personal volume. | Integrate official YouTube and Twitch players. Respect ads and account restrictions. Treat live sync as best effort. |
| 2.7 · Personalisation | Support animated backgrounds, video, effects and sound packs with motion and resource limits. | Let hosts offer defaults and exclusive themes. Users retain control. Validate assets and keep theme files free of executable code. |
| 2.8 · Voice intelligence | Offer optional local speaker isolation if evaluation supports it. Allow deletion of the voice profile. | Diagnose devices, echo, connectivity, bandwidth and codec support with guided recovery. |
| 2.9 · Mobile | Build native iPhone calling with background audio, routing, notifications and App Store distribution. | Continue a call, stream, shared activity or chat on another device with explicit handoff. |
| 2.10 · Sharing | Add opt-in replay, trimming and sharing with clear recording permissions. | Evaluate Jellyfin, PeerTube, Vimeo and supported local or direct video sources. |
| 2.11 · Self-hosting | Guide operators through verified backups, restore and host migration. | Share channel, role, permission and theme templates without private data. |
| 2.12 · Platforms | Bring native background calls, routing and notifications to Android. | Add a native Linux desktop client with PipeWire capture and supported hardware acceleration. |

Keep the browser client supported throughout. Share the Rust core, interface components and design rules where practical. Put capture, hardware codecs, OS permissions, credentials, notifications and lifecycle integration behind platform adapters. Start benchmarking personalised suppression during 2.2 and test iPhone audio recovery early. Keep experimental work out of stable builds until it meets the same review criteria.

### Required at every step

- **Before coding** — define the user journey, baseline, acceptance checks, permission and data boundaries, likely failures and rollback. Review the design and threat model before adding a capability.
- **During implementation** — reuse shared components and tokens. For a new pattern or spec change, compare at least three labelled options in matching synthetic frames, get a maintainer decision and retain alternatives. Include affected phone and Windows caption states. Test keyboard, touch, scaling, contrast and reduced motion.
- **Before merge** — require independent code, security and visual review. Check dependencies and licences, protect local data, validate untrusted input and add regression coverage. Follow [CONTRIBUTING](CONTRIBUTING.md) and [the testing guide](docs/testing.md).
- **Before release** — compare voice and video latency, frame times during gaming, bandwidth, idle CPU and memory, server load, startup and package size against stable. Investigate regressions and record trade-offs. No unresolved critical or high security findings. Separate automation, emulation and real-device evidence.
- **Distribution** — use alpha builds for experiments and public release candidates for feature-complete validation. Verify upgrade, backup and rollback, tag CI, downloads, release artwork and [protected promotion](docs/playtest.md#stable-latest-promotion-gate). Ship fixes in the current patch line, starting with 2.0.x. Reserve breaking changes for a major release.

## Noise 2.0.0

See the [release notes](docs/releases/v2.0.0.md) for what changed, the [design decisions](docs/design-system/decisions.md) behind the interface and the [contribution guide](CONTRIBUTING.md) to propose an improvement.

Status is per work package (WP). A ticked item is built and has passed review.

### First impression

- [x] Design tokens, bundled Figtree and JetBrains Mono, built-in and custom themes, message density, an automated contrast check (WP1)
- [x] App shell: server rail with a DM entry, server name and icon set by the owner for everyone, channel topics, one voice panel, a statusline you can turn off, layouts from wide screens down to phone width, caption buttons in the Windows app's header (WP2)
- [x] Text chat: grouped messages, markdown with code blocks and Copy, hover toolbar, replies that jump to the original, go-live rows with Watch, composer card with slash commands, NEW divider and jump bar, empty states (WP3)
- [x] Inline join prompt, listen-only when the microphone is blocked, call dock under the stage (WP7)

### Discord parity

- [x] Unread counts, mention badges, per-channel notification levels and mute, kept by the host and synced across devices (WP4)
- [x] Plainer outbox states with a recovery action for each, and an Unsent list (WP3)
- [x] Call stage: Focus and Grid, letterboxed stream, filmstrip, Watch from chat and member cards without joining voice (WP7)
- [x] Full-screen settings with search, scope labels and server save states; voice activity with a live threshold meter; noise suppression (WP10)
- [x] Ctrl K command palette, shortcut sheet, keybinds page with conflict warnings, and rebindable global mute and deafen in the Windows app (WP9, WP14)
- [x] Invite page that shows who invited you and explains each failure (WP11)
- [x] Message search with the result shown in context (WP5)

### Differentiators

- [x] Go live sheet with a thumbnail picker in the Windows app and the Windows or browser picker as fallback, presets, audio choice and an upload estimate; Sharing menu to change source while live (WP8)
- [x] Room preview before joining: speaking rings and stream stills (WP7)
- [x] Connection popover behind every ping (WP7)
- [x] Server health for owners: reachability checks, resources, update and rollback steps (WP12)
- [x] Phone layout and an installable web app for iOS and Android (WP13)
- [x] Threads and pinned messages (WP6)

### Finishing the release

- [x] A sweep of error, empty and loading states, and the release backlog from every review (WP14)
- [x] Every theme verified on every screen (WP15)
- [x] README, docs, roadmap and release notes (WP16)
- [x] A final screen-by-screen parity pass at three sizes (WP17)
- [x] Room previews and streaming v1 on by default on every host; set `NOISE_VOICE_PREVIEW=0` or `NOISE_STREAMING_V1=0` to turn one off
- [x] Lower other apps while people talk, in the Windows app

### Stable release and 2.0.x follow-up

Every stable release requires [tag checks and gated promotion](docs/playtest.md#stable-latest-promotion-gate) of the verified image and downloads.

- [x] Configure the protected GitHub production environment with the maintainer as required reviewer and deployments restricted to version tags.
- [x] Rehearse RC18 → 2.0.0 → RC18 backup, restore and rollback on an isolated Compose stack. Verify owner login, role visibility, chat, attachments and two-way voice.

Track field results after launch and ship fixes in 2.0.x. Include device and version details in [reports](docs/testing.md).

- [ ] **Windows real-hardware pass**: install 2.0.0 and upgrade from RC18 on Windows, verify tray-close and microphone state during an active call, switch game capture and audio sources mid-stream, exercise two remote streams plus self-share, and verify HDR and multi-monitor fullscreen where advertised
- [ ] **Phone real-device pass**: test the real on-screen keyboard, rotation, blocked microphone state and recovery on iPhone and Android
- [ ] **Screen-reader verification**: have NVDA and VoiceOver users check channel chat logs (`role="log"` / `aria-live="polite"`) so changing channels or signing in does not repeat history
- [ ] **Shaped-network media and Linux image pass**: exercise a Windows sender to native and browser viewers over shaped RTT links (20, 50, 80 and 120 ms) with periodic large keyframes and simultaneous voice, and run the full browser rooms suite against the rebuilt candidate Linux image
- [ ] **Returning to 1.x** — test uninstalling and reinstalling the Windows app and restarting a separate pinned 1.x server with its original state.

### Field research and maintenance

Use these cases to inform upcoming features and independent fixes.

- **Native iPhone calling and App Store distribution.** Test two-way speech in the installed web app on speaker, receiver and Bluetooth at 100% and 200%. Repeat with screen lock, app switching, Siri, incoming calls and route changes. Check for silent playback, clipping and microphone recovery after returning. Keep mute and Listen only intact. If background speech or routing remains unreliable, prototype a native call engine with [AVAudioSession](https://developer.apple.com/documentation/avfaudio/avaudiosession/category-swift.struct/playandrecord), audio background mode and [CallKit](https://developer.apple.com/documentation/CallKit). A web view alone still depends on WebKit audio lifecycle behaviour. [WebKit issue 291892](https://bugs.webkit.org/show_bug.cgi?id=291892) describes a resumption failure in installed web apps. Verify each supported iOS version on real hardware before promising background calls.

- Settings and sharing polish: segmented choices for the streaming options, clearer recovery when an audio device disappears, and turning on audio after a video-only browser share.
- Phone edge cases: tablets resized to a short window and zoomed soundboard buttons.
- Steadier tests: event-driven waits in the suites that still time out under load.

## v1.4.4 — Released

### `str0m` TWCC/Drain Fix, H.264 Level 5.2, Full Capture/BWE Diagnostics & Native NVENC AV1 Desktop Sharing

- [x] **Fixed `str0m` run-loop contract, per-datagram TWCC timestamps, UDP send error accounting & oversize-frame repair** ([src/rtc.rs](src/rtc.rs)): every received UDP datagram gets its own `Instant::now()` (fixing zero-span TWCC bursts that caused Chromium GCC probe rejection), each `Rtc` mutation drains to `Output::Timeout` before the next, `try_send_to` errors are counted with rate-limited warnings, and oversize frames trigger keyframe repair instead of silently dropping
- [x] **Upgraded server H.264 SDP advertisement from Level 3.1 → Level 5.2** ([src/rtc.rs](src/rtc.rs)): advertises High/Main/Constrained-Baseline/Baseline Level 5.2 (`0x640034` / `0x4d0034` / `0x42e034` / `0x420034`) with RTX for proper 4K60/120 negotiation, and sets balanced SDP hints (`8 Mbps` start, `1.5 Mbps` floor, `30–40 Mbps` max + `b=AS:`)
- [x] **Reverted `contentHint = 'motion'` 2 fps collapse & upgraded live Stats diagnostics** ([src/browser/screen-share.mjs](src/browser/screen-share.mjs), [src/browser/room-media.mjs](src/browser/room-media.mjs)): removed the `'motion'` hint that triggered WebRTC's webcam QP scaler under `maintain-resolution`, while keeping `L1T1` and adding capture FPS, encoded FPS, encode ms/frame, selected-pair BWE Mbps, RTT, and remote packet loss to the self-view Stats overlay
- [x] **Wired native zero-copy GPU WGC + CUDA + NVENC AV1 sharing into `Noise.exe`** ([src/desktop/native_share.rs](src/desktop/native_share.rs), [src/desktop/mod.rs](src/desktop/mod.rs), [src/bin/probe/share_picker.rs](src/bin/probe/share_picker.rs), [src/window_capture/pool.rs](src/window_capture/pool.rs), [src/browser/screen-share.mjs](src/browser/screen-share.mjs)): Windows Desktop now defaults to native GPU capture (`Native GPU capture (NVENC AV1)` toggle in Settings) using stdin-only credentials (never written to disk), LUID-matched NVIDIA adapter selection on dual-GPU PCs, clean child teardown on stop/exit, and automatic fallback to browser `getDisplayMedia()` when unsupported

## v1.4.3 — Released

### High-FPS 4K60/120 Game-Share Bitrate Unlock & H.264/H.265/VP9 Relay Keyframe Priority

- [x] **Unlocked full 60/120 fps & high-bitrate hardware game encoding on real `getDisplayMedia()` captures** ([src/browser/screen-share.mjs](src/browser/screen-share.mjs), [src/browser/room-media.mjs](src/browser/room-media.mjs)): sets `video.contentHint = 'motion'` for `>= 60 fps` shares (switching Chromium out of throttled `kScreensharing` mode into full-rate `kRealtimeVideo` NVENC/D3D12 encoding) paired with `degradationPreference: 'maintain-resolution'`, `scaleResolutionDownBy: 1.0`, and `scalabilityMode: 'L1T1'` (with safe fallback retry so temporal SVC never halves 60 → 30 fps)
- [x] **Higher default bitrates & SDP startup/floor hints** ([src/browser/screen-share.mjs](src/browser/screen-share.mjs), [src/rtc.rs](src/rtc.rs)): raised auto defaults (`720p60: 8 Mbps`, `1080p60: 14 Mbps`, `1440p60: 20 Mbps`, `2160p60: 30 Mbps`, `2160p120: 40 Mbps`), raised SDP `x-google-start-bitrate` from `6 → 15 Mbps` and `x-google-min-bitrate` up to `6 Mbps`, and added explicit `b=AS:<kbps>` bandwidth lines on published video sections
- [x] **Fixed H.264 / H.265 / VP9 keyframe recognition & 2 MiB max frame size in the QUIC relay** ([src/frame.rs](src/frame.rs)): recognized `H264`, `H265`, and `VP9` wire headers in `frame::video_keyframe()` so keyframes get QUIC send priority, RTT ACK grace, and startup keyframe gating alongside VP8/AV1, and raised `MAX_FRAME` from 1 MiB → 2 MiB for high-bitrate 4K IDR keyframes
- [x] **Self-monitoring stats & clean playback** ([src/browser/room-media.mjs](src/browser/room-media.mjs)): displays live outbound `Send:` telemetry inside the Stats overlay when viewing your own share and sets `disableRemotePlayback = true` on live `<video>` elements

## v1.4.2 — Released

### Real-World 4K60 Hardware Auto-Selection & 4 MB WebRTC Socket Buffers

- [x] **Fixed `Automatic` codec selection on dual-GPU Windows systems** ([src/browser/screen-share.mjs](src/browser/screen-share.mjs)): Chrome's `mediaCapabilities` falsely reports `H.264` as `!powerEfficient` while marking weak Intel iGPU `VP9` as `powerEfficient` (which stalls at 4K). `Automatic` now uses confirmed HW AV1 → **H.264** (`D3D12VideoEncodeAccelerator` / NVENC / AMF / QSV, verified **4K @ 55–60 fps @ 14–20 Mbps** on RTX 5090 with hardware D3D11 decode!) → VP9 → VP8
- [x] **4 MB `SO_RCVBUF` / `SO_SNDBUF` on the WebRTC UDP socket** (`src/rtc.rs`, up from Linux's 212 KB default) to eliminate kernel drops on high-bitrate 4K60 WAN bursts

## v1.4.1 — Released

### Modern Hardware Video Codecs, High-Bitrate `str0m` Tuning & Ultra-Low-Latency Streaming

- [x] **Full modern hardware codec suite (`AV1`, `H.265/HEVC`, `H.264`, `VP9`, `VP8` fallback)** across the server relay (`src/rtc/media.rs`, `src/product.rs`, `src/rtc.rs`) and browser/desktop clients — automatic hardware-first negotiation (`AV1 (hw) → H.264 (hw) → VP9 (hw) → VP8`) with multi-step runtime fallback and High/Main/Baseline H.264 profile ranking
- [x] **Eliminated `str0m` 30-packet reorder overflow & PLI storms**: raised `reordering_size_video` from `30` → `512` packets, `send_buffer_video` from `1000` → `2048` packets, coalesced upstream publisher PLIs, and applied `x-google-*-bitrate` hints across all matching payload types
- [x] **3–5× lower server RTC CPU & lower forwarding jitter**: upgraded `rtc::drive()` with O(1) peer address lookup, 64-packet/command batch draining, and dirty/timer-due session pumping
- [x] **Ultra-low-latency WebRTC playout & HW/SW telemetry**: set `jitterBufferTarget` / `playoutDelayHint` (`20 ms` video, `15 ms` audio) and upgraded Stats overlay + sharer preview cards with `(HW)`/`(SW)` codec status, jitter buffer delay, dropped frames, and live outbound Mbps/resolution/FPS

## v1.4.0 — Released

### Clean Rust + WebView2 Windows Desktop Rewrite, WebRTC/Audio Fixes, KLIPY GIFs & Voice Channel Chat

- [x] **Clean Rust + Edge WebView2 Windows Desktop client (`Noise.exe`)**: replaced ~11.5k lines of C# 5 WinForms (`desktop/*.cs`) and `noise-probe.exe` stdio IPC with a single-codebase GPU-composited UI (`src/browser/`), native Win32 `WH_KEYBOARD_LL`/`WH_MOUSE_LL` sub-millisecond global Push-to-Talk (including Mouse 4/5/Middle) & `Ctrl+Shift+M`/`D` hotkeys, dark DWM titlebar, system tray, single-instance lock, legacy profile auto-migration, and pure-Rust GitHub Releases update checker
- [x] **Fixed Web screen-sharing breakage & blur/reloading**: fixed `tune_sdp` blank-line SDP bug for VP8, fixed dead AV1→VP8 fallback, eliminated unwatched 150 kbps REMB startup collapse, retained `video/rtx` retransmission, fixed PLI coalescing, added 5 s ICE `disconnected` grace period, and eliminated sharer preview `<video>` teardown/reloading
- [x] **Fixed Windows native audio crackling & 640×360 viewer blur**: fixed deterministic RTP-grid misalignment in `Lane`, enabled Opus in-band FEC decode, added soft-knee mixer limiter, requested 1 ms Windows timer resolution (`timeBeginPeriod(1)`) with full WASAPI drain/refill, and sized the D3D swapchain dynamically to the host panel with `ResizeBuffers`
- [x] **Fixed all Web UI hover & redraw glitches**: preserved active pill/channel highlights on hover, eliminated voice-room hover reflow, added `pointer-events: none` on hidden share buttons, scoped global button hover away from icon buttons, and prevented unnecessary sidebar/member DOM teardown on refreshes
- [x] **Server-proxied KLIPY GIF Search & Trending (`NOISE_KLIPY_API_KEY`)**: pure-Rust `webpki-roots` TLS (works inside `FROM scratch` Docker images), anonymous per-member `customer_id`, TTL caching, and animated GIF picker with Favorites, Paste URL, Upload, and `"Powered by KLIPY"` attribution
- [x] **Discord-style Text Chat inside Voice Channels**: collapsible side chat panel with unread indicator dot, live push updates, typing indicators, offline sync support, and full composer
- [x] **Build disk hygiene**: configured `debug = "line-tables-only"` and `split-debuginfo = "packed"` in `Cargo.toml` to prevent local Cargo PDB bloat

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

## Later

The phone app moved into the redesign above as an installable PWA (WP13), without a native wrapper.

- [ ] GPU-accelerated Windows UI renderer refresh (full native animated canvas for chat/reactions/GIFs) (`Large`)
- [ ] Spatial / 3D positional audio and multi-track per-app capture enhancements (`Large`)
- [ ] End-to-end encrypted (E2EE) optional voice/DM rooms (`Large`)
