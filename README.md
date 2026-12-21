<p align="center">
  <img src="assets/icon.svg" alt="" width="96" height="96">
</p>

<h1 align="center">Noise</h1>

<p align="center">
  <strong>Voice, chat and game sharing on a server you run yourself.</strong><br>
  Talk while you play, watch two friends' games side by side, and keep every message on your own host.
</p>

<p align="center">
  <a href="#get-started">Get started</a> ·
  <a href="#screenshots">Screenshots</a> ·
  <a href="docs/playtest.md#host-on-linux-or-unraid">Host a server</a> ·
  <a href="ROADMAP.md">Roadmap</a> ·
  <a href="https://github.com/jmpijll/noise/releases/tag/v2.0.0-rc.18">Releases</a>
</p>

<p align="center"><strong>Windows x64 &nbsp; · &nbsp; Web &nbsp; · &nbsp; Docker &nbsp; · &nbsp; GPL-3.0-only</strong></p>

[![Noise RC18. A new inbox, portable Noise ID, game audio switching, Windows alerts and clearer themes.](docs/releases/v2.0.0-rc.18.png)](docs/releases/v2.0.0-rc.18.md)

## Try the 2.0 public playtest

[**Windows setup**](https://github.com/jmpijll/noise/releases/download/v2.0.0-rc.18/Noise-Setup.exe) &nbsp; · &nbsp; [**Run your own host**](docs/playtest.md#host-on-linux-or-unraid) &nbsp; · &nbsp; [**RC18 notes and checksums**](https://github.com/jmpijll/noise/releases/tag/v2.0.0-rc.18) &nbsp; · &nbsp; [**Report a problem**](https://github.com/jmpijll/noise/issues/new)

An invite is enough to join from a browser. For the Windows overlay and game capture, install the matching RC18 client. Hosting for the first time? Follow the [setup guide](docs/playtest.md) with the RC18 source tag.

> [!IMPORTANT]
> **Upgrading from Noise 1.x is a breaking change.** Keep pinned 1.x servers and their data separate: Noise 2.0 requires a fresh data directory and matching 2.0 clients, and a 2.0 host refuses 1.x data untouched. Do not overwrite a running 1.x `compose.yaml` in place—use an [isolated 2.0 Compose stack with distinct host ports](docs/playtest.md#run-20-alongside-a-pinned-1x-server) to run 2.0 alongside 1.x (if 2.0 was accidentally started in place, follow the [1.x server return steps](docs/playtest.md#returning-a-1x-server-after-an-accidental-in-place-20-start) to check out `v1.4.4` and restart with your untouched data). Existing 1.x Windows users should wait to install 2.0 until their server moves; the 1.x and 2.0 MSIs share an upgrade code and block downgrades, so returning to 1.x requires uninstalling Noise 2.0 in Windows Settings before reinstalling a saved 1.x installer. Back up existing 2.0 state before changing builds and [rehearse restore and rollback](docs/playtest.md#rehearse-upgrade-backup-restore-and-rollback).

## Built for game night

Noise is for a group of friends who want Discord's rooms and chat on a host they control. One small server holds the accounts, channels and history. Friends join from the Windows app, a browser or their phone, with an invite link from the owner.

- **Talk while you play.** Voice rooms with Opus, mute and deafen, per-person volume from 0 to 200 %, speaking rings and a per-server soundboard. A live meter sets the voice-activity threshold, and noise suppression runs on your device. The Windows app adds push-to-talk, mute and deafen keys that work inside fullscreen games, and you choose the keys. It can also lower your game and music while other people talk.
- **Look before you join.** Select a voice room to see who is in it. Join with your microphone, listen only, or check your devices first. Listen only never opens the microphone.
- **Share your game.** Go live with `720p30`, `1080p60`, `Auto` (1440p60) or `Custom` to set the codec, resolution, frame rate and bitrate yourself. Streams use AV1, H.265, H.264, VP9 or VP8 at up to 4K and 120 fps, encoded in hardware where your browser and GPU support it. Auto checks your encoder and the decoder reports from people in voice. It favors hardware AV1 or H.265 when compatible, retries other suitable codecs if negotiation fails, and keeps the codec fixed once live. A manual choice is tried once. The Windows app has its own picker with live thumbnails of your games, windows and screens, and probes NVIDIA NVENC for AV1, HEVC (H.265) and H.264. Auto uses the room’s decoder reports to choose among available hardware encoders. HEVC needs confirmed viewer support. Native HDR requires 10-bit AV1. Change the source, quality or audio while you are live, without ending the stream.
- **See who’s talking.** The optional [Windows voice overlay](docs/native-client.md#using-the-voice-overlay) puts avatars in a corner of a windowed or borderless game and highlights the current speaker.
- **Watch it whole.** The call stage letterboxes a stream instead of cropping it, with Focus and Grid views, a strip of the people in the call and the room's chat beside it. Watch two streams side by side and choose which game you hear. You can watch without joining voice, so your microphone stays closed.
- **Chat that reads well.** Grouped messages, markdown with code blocks and Copy, spoilers, replies that jump to the original, reactions, edits, custom emoji, GIFs, file attachments, slash commands and direct messages. When someone goes live, a row in chat offers Watch.
- **Threads, pins and search.** Reply in a thread without crowding the channel, and pin up to 50 messages per channel. <kbd>Ctrl</kbd>+<kbd>F</kbd> searches the host with `from:`, `in:`, `has:` and `during:` filters and shows each result in context; <kbd>Esc</kbd> takes you back.
- **See what's new.** Unread counts, mention badges, a NEW divider and per-channel notification levels with mute. The host keeps them, so reading on one device clears the other.
- **Find direct messages.** Select the Noise mark to browse the inbox. [Portable Noise IDs](docs/noise-id.md) let two people agree where to send new DMs across shared servers. Both people must have sent a message on a server before they can see each other’s linked IDs there. Old messages stay on their original server.
- **Choose what interrupts you.** Preview Clear, Bell or Classic in Settings → Notifications. Enable desktop notifications for Windows alerts. Live and ended stream notices are hidden from chat by default. Turn on **Stream activity in chat** under Appearance to show them.
- **Move by keyboard.** <kbd>Ctrl</kbd>+<kbd>K</kbd> jumps to any channel, room or person and runs actions such as Go live or Mute. <kbd>?</kbd> opens the shortcut sheet. The Keybinds page changes them and warns when two actions share a key.
- **Keep chatting offline.** History stays readable when the connection drops. Messages you write wait in an outbox, and each one that cannot be sent says why and offers Send, Discard or Copy text.
- **Take it with you.** On a phone, Noise switches to a phone layout with the call above the composer. Install it from the browser as an app on iOS or Android.
- **Make it yours.** Settings open full screen, with search. Choose from 13 themes, follow your system or build a palette from two colours. Accessibility controls motion and shortcut hints. Developer settings can show the bottom stats bar. The owner sets one server name and icon for everyone.
- **Invite your friends.** An invite opens a page that shows the server, who invited you and how many people are online. When a link no longer works, the page says why.
- **Own your server.** Roles, private channels, moderators and invites with an expiry and a use limit. The owner's health page shows who is online, video sent against your upload budget, CPU, memory and disk, and checks every port. A friend's Windows app can test the ports from outside, and update steps include a backup and a way back. An optional GPU image makes a smaller AV1 copy of a stream for viewers who need a lighter one.

## Screenshots

All screenshots use the demo server from the dev harness, with generated members, messages and streams.

<table>
  <tr><th>Chat</th><th>Voice</th><th>Watching a stream</th></tr>
  <tr>
    <td><img src="docs/screenshots/chat.png" alt="The After Hours demo server in the dark theme: server rail, channels with unread and muted rows, grouped messages with a code block, the NEW divider and Mara's go-live row with Watch" width="300"></td>
    <td><img src="docs/screenshots/voice.png" alt="The Lounge voice room in Grid view: Mara live with a Watch button, Jules muted, Theo speaking with a green ring, and the call controls below" width="300"></td>
    <td><img src="docs/screenshots/watch.png" alt="Watching Mara's stream letterboxed on the call stage, with the people in the call below it and the room's chat beside it" width="300"></td>
  </tr>
  <tr><th>Settings</th><th>Phone</th><th>Light theme</th></tr>
  <tr>
    <td><img src="docs/screenshots/settings.png" alt="Full-screen Settings on Voice and audio, with the voice-activity threshold meter, noise suppression and a toast confirming the change" width="300"></td>
    <td><img src="docs/screenshots/mobile.png" alt="The chat on a 390 by 844 phone screen during a call, with the call bar above the composer" width="300"></td>
    <td><img src="docs/screenshots/chat-light.png" alt="The same chat in the light theme" width="300"></td>
  </tr>
</table>

## Get started

### Join a server

Ask the owner for an invite, then pick how you join.

| Client | Get it | Needs |
| --- | --- | --- |
| Windows app | [Noise-Setup.exe](https://github.com/jmpijll/noise/releases/download/v2.0.0-rc.18/Noise-Setup.exe), which installs the runtimes it needs; the [MSI](https://github.com/jmpijll/noise/releases/download/v2.0.0-rc.18/Noise-Windows-x64.msi) for silent installs or the portable ZIP on [Releases](https://github.com/jmpijll/noise/releases/tag/v2.0.0-rc.18) | Windows x64; setup adds the Visual C++ x64 runtime and WebView2 when missing |
| Browser | Open the web invite | A current desktop Chromium browser, such as Chrome or Edge |
| Phone | Open the web invite, then add it to your home screen | Safari on iOS or Chrome on Android |

The invite page shows the server and who invited you; choose a display name to join. In the Windows app, paste the invite under **Connect to Server** first. The installer is unsigned: compare its SHA-256 with `SHA256SUMS.txt` on the release page, and when SmartScreen stops it choose **More info**, then **Run anyway**. [Joining a playtest](docs/playtest.md) · [Windows app](docs/native-client.md)

### Host a server

From the [RC18 source](https://github.com/jmpijll/noise/tree/v2.0.0-rc.18), create the [host configuration](docs/playtest.md#host-on-linux-or-unraid) first. The server image is [`ghcr.io/jmpijll/noise:2.0.0-rc.18`](https://github.com/jmpijll/noise/pkgs/container/noise), and [`compose.yaml`](compose.yaml) starts it with a persistent volume. Existing 2.x deployments keep their default `noise` project and `noise_state` volume; operators running alongside a pinned 1.x host should follow the [isolated 2.0 Compose guide](docs/playtest.md#run-20-alongside-a-pinned-1x-server).

```sh
docker compose --env-file ../host.env build server
docker compose --env-file ../host.env run --rm --no-deps server init /data/identity
docker compose --env-file ../host.env run --rm --no-deps server bootstrap /data/identity noise.example.org:47990
docker compose --env-file ../host.env up -d
```

`bootstrap` prints a single-use owner invite. Redeem it, then invite your friends from the app. Your `host.env` sets the public HTTPS origin and the public UDP address for calls; the [Linux and Unraid guide](docs/playtest.md#host-on-linux-or-unraid) shows the file, the router setup and a health check.

| Port | Use |
| --- | --- |
| UDP 47990 | Native connections, including GPU screen sharing from the Windows app |
| UDP 47991 | Browser and Windows app voice and video (WebRTC) |
| TCP 47992 | The web client and API, behind your HTTPS reverse proxy |

Once you are in, **Settings › Overview & health** shows the server's checks, resources and update steps. Room previews and the streaming extras are on by default; [an environment variable](docs/backend.md#room-previews-and-streaming-v1) turns either one off.

To serve Windows installers directly from your host at `/download/`, copy the packaged files and `manifest.json` into `./downloads` (or set `NOISE_DOWNLOADS`); see [Hosting Windows installer downloads](docs/backend.md#hosting-windows-installer-downloads).

To try a host on a Windows PC with Docker Desktop, follow [Run a host on Windows with Docker](docs/backend.md#run-a-host-on-windows-with-docker). Reverse proxies, certificates, storage limits, bandwidth budgets and the health page are in the [backend guide](docs/backend.md).

## Know the boundaries

RC18 is a playtest. The [release notes](docs/releases/v2.0.0-rc.18.md) include known limits and a quick test plan.

| Area | Current boundary |
| --- | --- |
| Platforms | A Windows x64 app, desktop Chromium browsers and a web app for phones. Other desktop browsers are untested. There are no macOS, Linux or native phone apps. Phone browsers cannot share a screen, so phones talk and watch but do not go live. |
| Builds | Noise-Setup.exe, the MSI and ZIP are unsigned, so Windows may warn before running them. |
| Native capture | The Windows app checks for NVIDIA hardware encoding of AV1, HEVC or H.264. HDR needs 10-bit AV1. Other PCs share through the browser picker. |
| Reachability | Every member must reach the host's WebRTC UDP port. The host advertises one address and there is no TURN relay, so a network that blocks UDP blocks calls. A host behind carrier-grade NAT needs IPv6, a VPS or another reachable PC. The outside test on the health page needs a member with the Windows app. |
| Bandwidth | The host sends one copy of a stream to each viewer. Set a video budget to share the uplink fairly; the shipped `compose.yaml` does not set one. |
| Smaller streams | Only on a host with an NVIDIA GPU and FFmpeg, such as the GPU image, and only for 8-bit SDR AV1 sources. |
| Search | Search runs on the host and covers the channels you can read now. Offline, it finds nothing. |
| Encryption | Clients reach the host over encrypted connections, but messages, files and media are not end-to-end encrypted. Whoever runs the host can read what is stored on it. |

## Privacy

Noise has no accounts outside your host, no analytics and no telemetry. Members, channels, history and files live in the host's Docker volume; back up that whole volume while the server is stopped.

A few features contact other services. Image and YouTube previews load as soon as a message shows; the others run only when someone uses them:

- **Check for updates** in the Windows app checks GitHub and the saved server’s download manifest when you click it.
- **Check for updates** on the owner's health page makes the host ask the same GitHub releases API, or `NOISE_UPDATE_FEED_URL` when set, only when the owner clicks it.
- **GIF search** works only when the owner sets `NOISE_KLIPY_API_KEY`. The host sends each search to KLIPY with an anonymous per-member ID, not your name. The GIFs themselves load from KLIPY's servers.
- **Image and YouTube links** in chat load their previews straight from those sites as soon as the message is on screen, without a click and without a referrer.

The health page is for the owner only, and its figures stay on the host. A reachability test runs only after the member who was asked accepts it. Their app contacts only the server's own public addresses, and the result records their name and the time, never their IP address. The installed web app's service worker caches only the client's own files; messages, files and media never go into it.

Fonts and icons are bundled with the client.

## Development

You need Rust 1.94 or later, Docker, and Node.js for the scripts. The Windows app also needs the Visual Studio C++ build tools and CMake, which builds the bundled Opus; the installer also needs Python 3 and WiX 4.

```powershell
cargo build --locked
cargo test --locked
./desktop/build.ps1
```

The client is plain JavaScript modules and CSS in `src/browser/`, with no build step. `node scripts/dev-ui.mjs` starts a temporary host with the demo server and serves the client from disk, and `node scripts/ui-shots.mjs` takes headless screenshots of each screen.

| Guide | What's in it |
| --- | --- |
| [Backend](docs/backend.md) | Host setup, invites, accounts, the native command interface, web and WebRTC, GPU renditions |
| [Windows client](docs/native-client.md) | The Windows app, the command-line client, offline history, native audio and capture |
| [v1 design](docs/v1-design.md) | Goals, offline history and the launch performance requirements |
| [Relay calibration](docs/relay-performance.md) | Transport measurements and how to reproduce them |
| [Media benchmark](docs/media-benchmark.md) | Capture-to-display timing |
| [Testing Noise](docs/testing.md) | Run the main user journeys, interpret timing results and check real devices |
| [Release notices](docs/release-notices/README.md) | Building the third-party notices for a release |

## License

Noise is licensed under [GPL-3.0-only](LICENSE). Third-party components keep their own licenses; each Windows release ships them in `THIRD-PARTY-NOTICES.txt`, and the fonts and icons are listed in the [release notices](docs/release-notices/README.md#graphics-and-test-media).

Built with Rust, Tokio, Quinn, str0m, SQLite, WebView2 and Lucide icons, with Figtree and JetBrains Mono typography.
