# Windows client

Noise for Windows shows a host's web client in Microsoft Edge WebView2 and adds what a browser tab cannot do: push-to-talk, mute and deafen keys that work while a game has focus, lowering other apps while people talk, a tray icon, a source picker with thumbnails, and GPU screen capture with NVIDIA NVENC. Chat, voice rooms, streams and most settings are the same as in the browser. [Web client](backend.md#web-chat)

## Install

New password sign-ins are valid for up to seven days. Noise for Windows saves the sign-in and its fixed deadline in protected storage for that server. Reopening the app does not extend it. When it expires, sign in again to continue. A session ending does not remove your portable Noise ID.

Download [Noise-Setup.exe](https://github.com/jmpijll/noise/releases/download/v2.4.0-rc.1/Noise-Setup.exe) to try the 2.4.0-rc.1 public playtest. It installs the Microsoft Visual C++ x64 runtime and the Microsoft Edge WebView2 Runtime when they are missing (Windows 11 includes WebView2), then Noise for the current Windows user with a Start menu shortcut, and offers to launch Noise. Only the Visual C++ step asks for administrator rights. Builds are unsigned: compare the SHA-256 of your download with `SHA256SUMS.txt` on the release page, and when SmartScreen stops setup choose **More info**, then **Run anyway**. For silent or managed installs use the [Windows x64 MSI](https://github.com/jmpijll/noise/releases/download/v2.4.0-rc.1/Noise-Windows-x64.msi) (`msiexec /i Noise-Windows-x64.msi /qn`); it installs per user without administrator rights but needs both runtimes already present, and reports a missing Visual C++ runtime. The release also has a portable ZIP.

> [!IMPORTANT]
> **Using a Noise 1.x server?** Noise 2.x clients cannot connect to 1.x servers, and 1.x clients cannot connect to 2.x servers. Do not install Noise 2.x (even if the 1.4.4 update check offers a newer GitHub release) until your server has moved to 2.x.

### Returning from 2.0 to 1.x

The 1.x and 2.0 Windows MSIs share an upgrade code, so Windows Installer blocks installing an older 1.x build over 2.0. To return to 1.x on Windows:

1. Close Noise completely (including from the system tray).
2. Back up `%LOCALAPPDATA%\Noise\desktop.json` if you want to keep a copy of your saved servers and desktop preferences.
3. Uninstall Noise 2.0 in **Windows Settings › Apps › Installed apps** (or run `msiexec /x` for the installed 2.0 MSI).
4. Reinstall your saved 1.x Windows installer (for example `v1.4.4`) and verify its SHA-256 against that release's `SHA256SUMS.txt`.

## Connect to a host

The welcome screen asks for a server address or an invite link. Paste the host's address (for example `noise.example.org`) or the whole web invite your host sent you, including the part after `#`. Noise saves each server you open; pick one from **Saved Servers** next time. An address starting with `127.0.0.1` or `localhost` opens over plain HTTP; any other address opens over HTTPS. The host needs web access enabled, as described in [Enable browser control](backend.md#enable-browser-control).

The Windows app stores its server list and desktop settings in `%LOCALAPPDATA%\Noise\desktop.json`. It does not open `noise://` native invites or 1.3 membership files; the command-line client below still does.

If a saved HTTPS server is unreachable when you open Noise, you can still read saved public messages and see messages waiting to send. This needs a complete copy of the server’s client from an earlier visit and an unlocked, unexpired sign-in. Private history waits for the server. Noise reconnects and sends waiting messages automatically. Signing out or removing the server removes its saved client.

### Several servers at once

Every server you open stays signed in and online: **Add a server** (the **+** in the server rail), **Switch server…** and the tray's **Switch server…** show the welcome screen without leaving the server you were on, and **Back** (or <kbd>Esc</kbd>) returns to it. Click another server in the rail or press <kbd>Ctrl+1</kbd>–<kbd>Ctrl+9</kbd> to switch to it; saved servers keep the order you added them in, the window title shows the active server (`<server> · Noise`), and the rail marks open servers with their unread count and the one you are in voice on with a speaker. Messages, mentions and notifications keep arriving from every open server, and clicking a notification shows its server and opens the channel even if that server was closed. Noise hides DM and voice invite banners while the browser share picker is open, including when you change sources. It keeps them hidden while the source is unknown or a whole display is shared. For native sharing, this protection begins when you choose a display or request a switch to one. Older server pages may omit the notification kind, so Noise cannot distinguish those banners.

The Windows taskbar shows unread direct messages and mentions across open servers, up to **99+**. The count clears when you catch up. The tray dot also includes other unread channel activity.

Links to a saved server open inside Noise instead of your browser; links to other websites and `/download/` files open in your browser. Launching Noise again with a saved server URL switches to it in the running window; launching with an unsaved server or invite link prefills the welcome screen so you can confirm before connecting. Addresses are handed directly to the running window and never written to a file.

You are in voice on one server at a time. Joining a voice room on another server leaves the first one's call (and ends a share there), and a notice names the server you left. Until then your call stays on the first server while you read or write on another: the push-to-talk, mute and deafen keys, the system tray (**Mute**, **Deafen**, **Leave call**, **Resume** / **Stop sharing**, **Switch server…**, **Open Noise**, **Quit Noise**) and **Stop sharing** act on the server you are in voice on. Up to five servers stay open; opening a sixth closes the one you looked at longest ago, never the one you are in voice on. Each open server costs about as much memory as a browser tab of the web client. To draw the rail, each open server's page learns which other servers you have open, their unread counts and which one you are in voice on; it never sees an invite link you opened another server with.

On a server page that reports audio devices, open the tray’s **Audio devices** menu during a call. A checkmark shows the current **Microphone** and **Output**. **Voice & audio…** opens the settings for the server with the call.

### Zoom, sleep, lock and text menus

* **Page zoom:** Use <kbd>Ctrl</kbd>+<kbd>+</kbd>, <kbd>Ctrl</kbd>+<kbd>-</kbd>, <kbd>Ctrl</kbd>+<kbd>0</kbd>, or <kbd>Ctrl</kbd>+mouse wheel to zoom between 80 % and 200 %. Noise remembers your zoom level on this PC across all open servers and keeps the custom caption buttons aligned with the header.
* **Lock, sleep and minimised windows** — When Windows locks or sleeps, Noise pauses native share video and audio. After you unlock or wake the PC, click **Resume** in Noise or the tray. If the capture helper fails to pause within one second of awake time, Noise ends the share and you need to start a new one. For browser capture, Noise asks the page to pause or stop, retries after five seconds and checks the page directly three seconds later. Noise reloads the page if it still reports sending or fails to answer within one second. A reload can disconnect the call. If a call ends during sleep, you can rejoin muted.
* **Changing windows** — Minimising an ordinary window chosen in Noise pauses its share. Restore the window and click **Resume**. Known games and active game-follow sessions can continue through Alt+Tab. For sources chosen in the Windows system picker, Noise cannot detect minimisation.
* **Right-click menus:** When WebView2 registers its context-menu filter, text fields keep Windows' native editing and spell-check menu (without browser commands such as Back, Reload or Inspect); otherwise WebView2's menu stays off and the page uses its own editing menu. Custom window caption buttons and the top resize strip open the Windows window menu on right-click.

A server you are not looking at keeps its call, unread counts and notifications, but cannot take over. Only the shown server can change Windows app settings, switch servers, check for updates or run a reachability test. Only the shown server in a Noise window in front can open links in your browser, record keys or ask for the clipboard. A call joined just before you switch servers still connects, and a dropped call can reconnect in the background for two minutes. Otherwise a hidden server that starts a call is asked to leave it, and its microphone requests are denied without saving the answer. Your saved name for each server stays as you set it in the launcher, and server pages do not see when you last used each server.

## Desktop settings

**Settings › Windows app** holds the options that only exist in the Windows app. They apply to this computer. In a browser the same page explains what the app adds.

| Setting | What it does |
| --- | --- |
| Native GPU capture (NVIDIA NVENC) | Captures the selected window or screen with Windows Graphics Capture. The picker offers AV1, HEVC (H.265) and H.264 when the driver opens those encoders with CUDA input. |
| In-game voice overlay | Pick a corner to see avatars and names during a call. A green ring and sound bars mark the speaker. A crossed-out microphone means muted. Choose **Off** to hide it. |
| Minimize to system tray on close | Closing the window keeps Noise running in the tray. |
| Launch Noise on Windows startup | Off by default. Starts Noise when you sign in to Windows. Only your account changes. Uninstalling this copy removes its startup entry. |
| Global hotkeys | Mute and deafen also work while Noise is in the background, including in a fullscreen game. The keys default to <kbd>Ctrl+Shift+M</kbd> and <kbd>Ctrl+Shift+D</kbd>; change them in **Settings › Keybinds**. |
| Global Push-to-talk | Hold the chosen key or mouse button to talk from any app. Off by default. The preset key is Right Alt. |
| Check for updates | Checks GitHub and your server’s download page. You can install official GitHub upgrades in the app. Server-only builds require a manual download. |
| Lower other apps while people talk | In **Settings › Voice & audio**. Turns other apps down, such as your game and music, by 20% or 50% while someone else in the call speaks. Off leaves them alone. |

**Settings › Keybinds** changes the keys. The global mute and deafen keys need <kbd>Ctrl</kbd>, <kbd>Alt</kbd> or <kbd>Win</kbd> with a key. The global push-to-talk key can be changed here too once it is turned on. The app records these keys itself and the page marks them **global**; it warns about a key that another action already uses.

### Updating Noise

While Noise is visible, it checks the connected server for updates about once a minute. A centered dialog offers **Reload** for interface changes. During a connected call, **Reload and rejoin** briefly disconnects you and returns you to the call. Noise waits if you’re sharing, watching or in voice on another device. Windows installation also waits for calls and shares on other open servers to end.

Choose **Skip** or press **Escape** to dismiss an interface update for this session. If the dialog also offers a Windows update, Noise remembers that skipped Windows version on this device for this server. You can still update from Settings. The next Windows release will prompt you again.

When you choose a Windows update, review the version in the Windows dialog. **Cancel** has focus. Choose **Update and restart** to continue. If an update check finds an installable release during a call or share, Noise waits until both end before sending a quiet reminder.

Noise looks for the matching Setup on the connected server first. Hosts can mirror the official Windows installer and its manifest under `/download/`. A missing or older mirror falls back to GitHub. A conflicting checksum blocks installation. Noise verifies the size and SHA-256 against GitHub independently, checks again for calls and shares and closes to run Setup. A compatible Setup reopens Noise after a successful update. If Windows reports a full-screen game, Noise starts minimised on the taskbar. With an older installer, reopen Noise from Start. Stable installations stay on stable releases. Older clients with **Get Windows update** need one manual upgrade to enable in-app installation.

### Using the voice overlay

In **Settings › Windows app › In-game voice overlay**, choose a corner. The change takes effect immediately and stays on this PC. The setting starts off and appears when both the Windows client and the connected server support it.

Join a voice channel and bring a game to the foreground. Use borderless fullscreen for the widest support. Noise also recognises some windowed games, including League of Legends matches. Exclusive fullscreen can hide the overlay. Noise checks the foreground window, so an unrecognised fullscreen app may also show it.

The overlay follows your call when you switch servers. Up to eight people appear at once, with active speakers taking priority. It uses the call’s existing speaking indicators and ignores mouse input. Leaving the call removes it. Windows is asked to exclude the overlay from capture, but some recording tools may still show it.

## Go live from the Windows app

**Go live** shows games, windows and displays with live thumbnails. You can also use the Windows picker. Choose a quality preset, then choose which sound goes with it. **Off** sends no share audio. App audio includes other windows from the same app. **All PC audio** can include notifications and other apps. It requires an explicit choice and excludes Noise playback. If Windows cannot exclude Noise, audio stays off and you see a notice. Microphone controls are separate.

While live, open **Sharing** to change the source, quality or sound. You can stop from the system tray. The local preview stays in the app. If you allow still previews in a room, Noise sends a separate small picture of your active share to that server about every 20 seconds, even with your preview hidden. Pausing stops new pictures. HDR requires a 10-bit AV1 session and uses a tone-mapped preview. PCs without a supported encoder use the browser picker. The desktop picker runs in its own frame to keep the window list local.

**Settings › Streaming › Share stream diagnostics** controls performance reports for this server. During a share or watch, compatible clients send technical readings every five seconds by default. The server owner can inspect recent samples in Overview & health. Reports exclude names, media, window titles and device identifiers.

**Automatic codec selection** checks the current voice room when the picker opens and again when you confirm. It prefers compatible hardware AV1, then HEVC when everyone reports support, with H.264 as the common fallback. Large shares favor hardware decoding. An empty room can start with AV1. On a PC with HEVC and H.264 only, an empty room starts with H.264. To override this, choose a codec in Custom. The codec stays fixed through quality changes, source switches and new viewers. Start a new share to change it.

For a headless hardware check on Windows with FFmpeg on the path, run `cargo test --locked --features native-nvidia --lib --test rtc native_h26x -- --ignored --test-threads=1`. The two tests use generated NV12 pictures. They exercise bitrate changes, decoding from a late IDR, and a loopback publication through the browser gateway.

### Following launcher-to-game windows

For League of Legends, open **Go live** in Noise for Windows. Select the lobby or an already running match under **Games** or **Windows**. Use **Native GPU capture**. Display shares, browser capture and the Windows system picker do not identify a launcher to follow.

Noise looks for a new match while sharing a recognised launcher. Starting from the match also enables return to the League client. When a tracked window closes, Noise allows up to 30 seconds for a replacement. Alt-tabbing keeps the current game selected. If several windows are plausible, use **Change source** to pick the right one.

Minecraft detection recognises Prism Launcher, MultiMC, CurseForge, Modrinth, ATLauncher, GDLauncher and other launchers. A shared Java runtime alone is insufficient. Noise checks the game window title or a game rendering window with evidence that the launcher started it. For a pack with a custom title and a detached launcher, select the game window directly. Other launcher rules cover Battle.net and Final Fantasy XIV.

### Changing sound while sharing

Open **Sharing → Stream audio**. **Shared app only** follows the captured app. **Another app** lets you select a different app explicitly while keeping the picture. If the selection disappears before you apply it, choose again. **All PC audio** can include conversations and alerts from other apps. Choose **Off** to stop sharing sound. These options depend on the Windows capture path and the installed client version.

Windows per-app audio follows a process tree. Protected audio or sound produced by a separate process may be absent. See [Microsoft’s application loopback sample](https://learn.microsoft.com/en-us/samples/microsoft/windows-classic-samples/applicationloopbackaudio-sample/). Check a live match with a listener before relying on automatic transitions for a broadcast.

### Mid-stream quality changes

With **Prioritize frame rate when bandwidth drops** on, native capture keeps the requested frame slots as bandwidth falls. Picture detail can still change with the available bitrate. With it off, a share above 30 fps can halve its cadence after one second below half the requested bitrate. It returns to full cadence after five continuous seconds above two thirds of the request. Bitrate limits still take effect immediately.

Browser capture can lower resolution under heavy motion. If restoring a larger image causes another slowdown within ten seconds, Noise waits 12 seconds before trying again, then 24 and at most 48 seconds on repeated failures. An explicit source or quality change clears that delay. A 4K60 upgrade needs three consecutive healthy samples at full size. The browser and the source itself can also change the actual frame rate.

### Windows capture modes

* **Borderless / windowed fullscreen vs. exclusive fullscreen:** Windows Graphics Capture captures borderless-windowed and DXGI flip-model ("fullscreen optimizations") games cleanly during automatic switches. Games forced into legacy DirectX exclusive fullscreen may present a blank or frozen frame while exclusive mode owns the display; switch the game to Borderless Windowed for reliable window capture and automatic launcher-to-game switching.
* **Capture border:** On Windows 11 (and Windows 10 builds with borderless capture support), native capture requests borderless Graphics Capture so no yellow OS capture border or topmost "Stop sharing" overlay covers your game. Older Windows 10 builds keep the OS border when Windows does not support `IsBorderRequired`.

## Test the server from outside

A server cannot test itself from the internet, so the owner's health page can ask a member to do it. When that happens, the Windows app shows who asked, and nothing runs until you start the test. The app then checks the server's HTTPS address, its native port and its WebRTC port from your network, and reports the result to the owner. [Server health for owners](backend.md#server-health-for-owners)

## Native capture details

On a PC with two GPUs, native capture selects the NVIDIA adapter. The app hands the capture helper its credentials over standard input and never writes them to disk.

## Build from source

```powershell
./desktop/build.ps1
./target/release/Noise.exe
```

Build on Windows x64 with Rust 1.94 or later, the Visual Studio C++ build tools and CMake (for the bundled Opus). The script builds `Noise.exe`, `noise-probe.exe` and `noise-server.exe` with native NVIDIA video, Windows capture, Windows audio and Opus. Add `-Test` to run the app's configuration self-check and the desktop unit tests. Keep the three executables together if you move them: native capture runs through `noise-probe.exe`. To build the installer, see [Build the Windows installer](playtest.md#build-the-windows-installer).

The interface comes from the host: the files in `src/browser/` are built into `noise-server`, so the Windows app shows the version the host runs. For quick iteration without a rebuild, use the dev harness in `scripts/dev-ui.mjs`.

## Native command-line client

The native client talks directly to the host using the server public-key pin in its invite. These commands use the membership file created by the Windows quick start. Store the membership file and the device database in a directory private to the current OS user. [Join a host](backend.md#run-a-host-on-windows-with-docker)

## Cached history and queued replies

Build the client and sync once while connected. Use the same device database for every server and a separate membership file per account.

```powershell
cargo build --locked --release --bin noise-probe
$client = "./target/release/noise-probe.exe"
$db = "./noise-state/device.db"
$me = "./noise-state/me.json"
& $client offline $db $me sync
& $client offline $db $me history 1
"Meet in voice?" | & $client offline $db $me queue 1
& $client offline $db $me outbox
& $client offline $db $me follow
```

`follow` syncs immediately and retries every 30 seconds. Ctrl+C ends the loop. A one-shot `sync` also checks delivery receipts, permissions, deletions and the current retention policy, sends eligible pending items and downloads retained files. The host reauthorizes each operation. A closed connection leaves pending items on the device.

| Operation after the membership file | Effect |
| --- | --- |
| `history <channel> [after-seq]` | Read up to 100 messages. The response gives the last sync, permission check, private-channel offline deadline and per-file availability. |
| `queue <channel> [file ...]` | Read message text from stdin and copy the named files into the outbox before returning the item ID. |
| `queue-image <channel> <mime> <file>` | Queue an inline image with its caption on stdin. |
| `save-file <channel> <attachment-id> <new-path>` | Export verified, fully cached bytes while channel access remains valid. |
| `outbox`, `send <item>`, `discard <item>` | Inspect pending work, explicitly send a held item, or remove it. `save-draft <file-id> <new-path>` exports an author's queued file. |
| `usage`, `budget <bytes>` | Inspect per-server payload usage or change the shared limit. The initial limit is 5,000,000,000 bytes. |
| `sign-out`, `sign-out --cancel`, `sign-out --confirm` | Pause delivery and inspect pending items, resume, or confirm erasure of this account's local cache, outbox and saved session. The result says whether the host also acknowledged sign-out. |

The cache evicts the oldest downloaded file payloads first. Text and file metadata count toward the limit. SQLite overhead and the protected outbox use additional disk space. A private channel's offline deadline lasts at most 24 hours after its last successful check. A client displaying an open view should expire it at the returned deadline and remove individual messages at their `expires_at_ms`. An authenticated revocation purges cached channel history and preserves the author's unsent drafts for export or deletion.

Items younger than one hour send automatically after reconnection. Windows and web clients check the age again before posting. If an attachment upload crosses the one-hour mark, the draft stays in the outbox for confirmation. Confirming reuses bytes already staged by the host while they are available. Drafts held after account recovery also require explicit confirmation. After recovery, obtain a new membership file using the saved server pin. Supply the password through stdin to `noise-probe sign-in <known-server-member-file> <new-member-file> <username>`. Fresh credentials for a different member cannot claim another member's drafts.

The Rust integration point is `noise_relay::offline::Device`. The equivalent browser API uses IndexedDB. [Native device store](../src/offline.rs) · [Browser client](backend.md#browser-history-and-outbox)

## Native audio and capture

```powershell
cargo build --locked --release --features windows-audio,opus-audio --bin noise-probe
& $client audio devices
```

Device enumeration reports the current Windows input/output endpoint IDs and communications defaults. A voice join opens microphone capture explicitly. Opening a listener opens only an output device.

| Operation after `audio` | Audio path |
| --- | --- |
| `listen <member> <channel> <audio-track[,track]> <seconds> [output-id]` | Receive Opus, decode selected tracks and mix them for WASAPI stereo playback. |
| `focus <member> <channel> <video-track\|none> <seconds> <mic-ids\|none> [output-id]` | Mix the chosen microphones with the focused share's associated stereo audio. Enter another video ID or `none` on stdin to change focus while listening. |
| `mic <member> <channel> <track> <seconds> [input-id\|default] [--aec output-id\|default]` | Capture a selected microphone and publish mono Opus. Requested echo cancellation is checked against the Windows endpoint. |
| `game <member> <channel> <audio-track> <seconds> <video-track> <selected-pid>` | Capture the selected Windows process tree, encode stereo Opus and associate it with the same member session's live video. |

`Listener::open_focused` and `select_focus` resolve the selection against the signed-in member's current channel presence. Each audio subscription follows a specific publication. When the game or its associated video ends, the game goes silent and the selected microphones continue. An invalid focus request keeps the prior selection. A caller driving continuous playback can await `prepare_focus` while rendering and commit the result through `apply_focus`.

Game and system capture start after the signed-in host confirms the video publication. Capture follows an in-place resize and stops when the video ends. For an existing native video publisher, pass its `publication()` identity to `native_audio::publish_game` with the selected input and a cancellation future. Applications that already have PCM can use `Publisher::open_game` directly. Reusing the track for a new share requires a new capture.

`client::audio::VoiceInput` handles arbitrary microphone packet sizes, mute, gain and push-to-talk while preserving the sample clock. `client::playback::PlaybackCatalog` resolves presence metadata into a watch set with the selected game's audio and ongoing microphones. `native_audio::Source::SystemExceptNoise` captures system playback excluding the current process tree. The Windows app must keep its own call and stream playback inside that excluded process tree when using this mode. [Capture](../src/native_audio/mod.rs) · [Publish and mix](../src/client/audio.rs) · [Watch selection](../src/client/playback.rs)

Call `window_capture::selected::SelectedSource::pick` from the owning UI thread and pump window messages while the user chooses an item. Cancelling returns an empty selection. Pass the selected item to `SelectedSource::publish` with a login, channel, track ID, SDR or HDR capture format and a stop receiver. The publisher follows server bitrate grants, sends requested keyframes for stationary content and updates the advertised dimensions after a resize. For a live picker with a codec choice, use `SelectedSource::publish_live` with `LiveOptions.codec`. Clients with pre-encoded frames can send AV1 units or H.264 and HEVC Annex B access units with `client::publish::VideoPublisher::join_video`. [Windows capture](../src/window_capture/selected.rs) · [Selected-item publisher](../src/window_capture/share.rs) · [Video publisher](../src/client/publish.rs)

The Windows HDR capture path uses an FP16 scRGB frame pool. It transforms linear light into BT.2020 before applying PQ and encoding limited-range P010 AV1. This preserves extended-range source values. Select HDR capture explicitly when the source is HDR. Windows defines scRGB level 1.0 as 80 cd/m². [Windows HDR colour handling](https://learn.microsoft.com/en-us/windows/win32/direct3darticles/high-dynamic-range) · [Windows Graphics Capture](https://learn.microsoft.com/en-us/windows/uwp/audio-video-camera/screen-capture)

`SelectedSource::publish` uses Auto. `publish_with_control` accepts a `ShareRateControl` with Auto or Manual and an optional status channel. The status includes the user's requested rate, server grant, effective rate and sender-uplink warning. Auto responds to delivery feedback. Manual keeps the user's target up to the current server grant. A zero grant pauses transmission. [Sender controls](../src/window_capture/share.rs) · [Transport feedback](../src/client/uplink.rs)

## Watch one or two native streams

Build the Windows viewer on an NVIDIA system with hardware decoding for the source codec. Watch accepts native AV1 and browser VP8 publications. Choose the active video track IDs from the channel's authenticated presence response.

```powershell
cargo build --release --locked --features native-nvidia,windows-capture --bin noise-probe
./target/release/noise-probe.exe watch ./noise-state/me.json 2 21,22
```

Each tile subscribes to one live publication and requests a fresh keyframe after loss. The same publisher can resize its source in place. The viewer verifies the new AV1 dimensions on an independent frame and fits it into the existing tile, preserving its aspect ratio. The host checks the publisher's session and generation on each format update. When a publisher leaves, its tile clears and the other continues. Reusing the same numeric track for a new share requires a fresh Watch. The process exits when both sources end, the window closes, the optional `--seconds N` duration elapses, or the operator presses Ctrl+C. The JSON result includes decoded pictures and successful DXGI presents per tile.

For HDR sources, automatic output checks whether Windows already has a 10-bit PQ display active on the presentation adapter. The viewer uses that output when available and otherwise tone-maps locally to SDR. `--sdr-output` forces SDR and `--hdr-output` requires the active PQ output. Video Watch opens receive connections and a render window. Voice input, game audio selection and output-device playback have separate controls. Application callers can use `NativeVideoReceiver` and `PresentationSink::open_playback` directly. `Av1Receiver` is also available for clients that require a declared AV1 format. [Receiving and cancellation](../src/client/playback/video.rs) · [Windows playback](../src/native_video/decoder/presentation/mod.rs)

## Reproduce the offline transport check

```powershell
docker build -t noise-relay:client-check .
cargo build --locked --bin noise-probe
python scripts/test-native-offline.py --image noise-relay:client-check --probe target/debug/noise-probe.exe
```

The check creates a private loopback host, disconnects it, queues a generated attachment, edits the original and reconnects twice. It checks one published message, verifies the exported bytes after disconnection, signs out offline and cleans up the temporary container, volume and credentials.
