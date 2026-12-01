# Windows client

The Windows app joins a Noise host from a pinned native invite, opens an existing membership, or signs in with an account on a known host. The server rail sits beside the channel list and the selected conversation. Chat, presence and Watch use the native host connection.

```powershell
./desktop/build.ps1
./target/release/Noise.exe
```

Build on Windows with Rust 1.94 or later and .NET Framework 4.8. The script uses the framework compiler installed with Windows. Keep `Noise.exe`, `noise-probe.exe` and `noise-server.exe` together if you move them.

1. On first launch, paste the complete `noise://` link, and enter a display name. If you have already redeemed the invite in the quick start, choose **Use a saved membership** and open `noise-state/me.json`.
2. Select a text channel. The newest page shows up to 50 retained messages. **Older** moves back one page and **Latest** returns to the current conversation. The app checks the host every ten seconds.
3. Type a message and press **Enter** to send. **Shift+Enter** adds a line. If a send fails, the text stays in the composer. Retrying the same draft reuses its message ID.
4. Click a voice channel to join and see its participants and available streams in the middle pane. Open a text channel to chat during the call, then click the joined channel name above the mic controls to return. The right pane lists people online across the server, grouped by role.
5. Open the settings gear by your profile and select **Themes**. Choose System, Dark, Light, Nord or a named custom palette.
6. Right-click the active server or open Settings to disconnect from that server. This ends its media and keeps the saved membership. The app saves new membership files under `%LOCALAPPDATA%\Noise\Memberships` and remembers the path of the last successful connection. Treat membership files as credentials. **Sign in with an account** uses a membership file to identify the pinned host, then accepts the username and password of an existing account.

The settings gear opens your profile, themes and connection settings. Owners also manage channels, sections, channel icons and role access there. Moderators and owners can inspect and revoke active server invites.

Select a server in the far-left rail to switch workspaces. The **+** beneath the list offers **Join** and **Host**. The server context menu lets you rename the server on this PC. Memberships are identified by their server public-key pin.

Choose **Host a server** on the welcome screen or under **+** in the server rail to start the bundled Windows server. **This PC only** listens on loopback. For friends on the LAN, choose your LAN address, allow incoming UDP on the selected port and send a native invite. Closing the client leaves the server running. Reopen **Host a server** and choose **Stop server** to stop it. Restarting uses the same server identity and accounts. For a public host with HTTPS browser access, follow the [Docker host guide](playtest.md#host-on-linux-or-unraid).

Owners and registered members can select **Invite a friend**, choose the expiry and maximum uses, and copy a pinned native link. The defaults are one day and one use. Watch binds to the stream selected in the room. If that publisher leaves and another reuses its track number, select the new stream explicitly.

Open the voice options to choose your microphone and playback device. **Test microphone** shows a local input meter before joining. **Listen only** opens playback with the microphone off. Choose **Speakers** to request Windows echo cancellation on a compatible device or **Headset** for the raw input. During a call you can change gain, echo cancellation, and transmit mode. Open-mic mode offers **Mute**. Push-to-talk uses **Hold to talk** or the spacebar while that button has keyboard focus. Releasing it or switching away from Noise mutes the microphone.

**Share screen** opens the share settings, then the Windows source picker. Select SDR or HDR, the frame rate, and an Auto or Manual bitrate. Sharing requires a Windows Graphics Capture compatible system and an NVIDIA AV1 encoder. Game audio defaults to off. Choose an application under **Share audio from** to include that process and its children. Viewers can choose one watched game's audio in the voice controls alongside voice. **Stop sharing** ends that publication. Changing voice rooms or disconnecting ends the room's media.

In Stream view the live badge, format and playback controls sit over the video. Use **Listen to game** on shares with game audio, adjust the volume, or use **Theater** to expand the stage. Switching to Grid or a text channel keeps playback connected.

Use **+** in the composer to attach files. Image thumbnails appear above the composer and inside messages alongside the filename and size. Windows uses installed image codecs for PNG, JPEG, GIF, WebP and AVIF and shows the first frame of animated images. For a file without a preview, the filename and save action stay available. Click the filename beneath a preview or choose **+ → Save attachment…** to save the original. You can paste a screenshot, add a caption, or send the file on its own. Queued attachments keep a local copy for retry or export. Saving a received file verifies its SHA-256 digest. The composer keeps separate text drafts for each channel until disconnect or exit.

### Test Windows chat against a disposable host

```powershell
docker build -t noise-relay:desktop-check .
./desktop/build.ps1 -Configuration debug -Test
python desktop/test.py --image noise-relay:desktop-check --check target/debug/Noise.DesktopCheck.exe
```

The check drives a hidden Windows form against a fresh loopback-only relay in Docker. It exercises chat, sign-in, session revocation, pin rejection, embedded branding and custom theme persistence. A synthetic publisher advertises three AV1 tracks through the relay. The check verifies the participant list, private-room filtering and the two-stream selection limit. Stand-in media helpers verify viewer launch and shutdown, listen-only joining, push-to-talk press and release, and independent sharing and voice lifetimes. Hardware capture, playback and picker interaction require a separate device test. The check removes its temporary membership files, volume and container.

## Native command-line client

The native client talks directly to the host using the server public-key pin in its invite. These commands use the membership file created by the Windows quick start. Store the membership file and the device database in a directory private to the current OS user. [Join a host](../README.md#run-a-host-on-windows-with-docker)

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

Game and system capture start after the signed-in host confirms the video publication. Capture follows an in-place resize and stops when the video ends. For an existing AV1 publisher, pass its `publication()` identity to `native_audio::publish_game` with the selected input and a cancellation future. Applications that already have PCM can use `Publisher::open_game` directly. Reusing the track for a new share requires a new capture.

`client::audio::VoiceInput` handles arbitrary microphone packet sizes, mute, gain and push-to-talk while preserving the sample clock. `client::playback::PlaybackCatalog` resolves presence metadata into a watch set with the selected game's audio and ongoing microphones. `native_audio::Source::SystemExceptNoise` captures system playback excluding the current process tree. The Windows app must keep its own call and stream playback inside that excluded process tree when using this mode. [Capture](../src/native_audio/mod.rs) · [Publish and mix](../src/client/audio.rs) · [Watch selection](../src/client/playback.rs)

Call `window_capture::selected::SelectedSource::pick` from the owning UI thread and pump window messages while the user chooses an item. Cancelling returns an empty selection. Pass the selected item to `SelectedSource::publish` with a login, channel, track ID, SDR or HDR capture format and a stop receiver. The publisher follows server bitrate grants, sends requested keyframes for stationary content and updates the advertised dimensions after a resize. Clients that already produce encoded AV1 units can join and send them with `client::publish::Av1Publisher`. [Windows capture](../src/window_capture/selected.rs) · [Selected-item publisher](../src/window_capture/share.rs) · [AV1 publisher](../src/client/publish.rs)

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
