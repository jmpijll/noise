<p align="center">
  <img src="assets/icon.svg" width="82" height="82" alt="">
</p>

<h1 align="center">Noise</h1>

<p align="center">
  <strong>Voice, chat and game streaming for a group of friends.</strong><br>
  One of you hosts the server. Everyone else can join with a link.
</p>

<p align="center">
  <a href="https://github.com/jmpijll/noise/releases/download/v2.4.0-rc.1/Noise-Setup.exe"><strong>Download the Windows playtest</strong></a> &nbsp; · &nbsp;
  <a href="#join-your-friends">Join in a browser</a> &nbsp; · &nbsp;
  <a href="docs/playtest.md#host-on-linux-or-unraid">Host with Docker</a> &nbsp; · &nbsp;
  <a href="https://github.com/jmpijll/noise/releases/tag/v2.4.0-rc.1">2.4 public playtest</a>
</p>

> [!IMPORTANT]
> **Already on Noise 1.x?** Keep your current app until your group moves to 2.x. Hosts need a fresh data directory. [Run both versions side by side](docs/playtest.md#run-20-alongside-a-pinned-1x-server).

[![A friend streams Starfall in Lounge with four people in voice and the room chat open beside the game.](docs/screenshots/watch.png)](docs/screenshots/watch.png)

## Join your friends

1. **Open your invite.** The person running your server sends you a private link. Open the whole link in a desktop Chromium browser, or paste it into **Connect to Server** in the Windows app.
2. **Pick a name.** Each server has its own accounts and nicknames. You can use a different name on each one.
3. **Choose a room.** See who’s there before joining. Pick **Listen only** to keep your mic off, or select **LIVE** beside a friend to watch.

**On a phone** open the link in Safari on iPhone or Chrome on Android. Use **Add to Home Screen** or **Install app** for quicker access. You can talk, chat and watch on your phone. Start a stream from a computer.

**On Windows** the x64 app adds game capture, an optional voice overlay and global shortcuts. The installer is unsigned. [Compare its SHA-256 checksum](https://github.com/jmpijll/noise/releases/download/v2.4.0-rc.1/SHA256SUMS.txt) before running it. The [release page](https://github.com/jmpijll/noise/releases/tag/v2.4.0-rc.1) also has an MSI and a portable ZIP.

**On Mac** download [Noise for Apple Silicon](https://github.com/jmpijll/noise/releases/download/v2.4.0-rc.1/Noise-macOS-arm64.zip) for an M1 or newer running macOS 14 or later. Open the ZIP, move Noise to Applications and use your server’s HTTPS address or invite. Closing the window keeps your call running. Choose Quit to disconnect. [Mac guide](desktop/macos/README.md)

## Game night in Noise

- **Two friends going live?** Watch both games side by side, pick whose game you hear and adjust it separately from everyone’s voices.
- **Sharing your own game?** Switch the picture or audio source mid-stream. Choose a preset or set your own resolution, frame rate and bitrate. Available codecs depend on the sender and viewers.
- **Catching up later?** Search a channel, open a thread or select the Noise logo for your inbox. With a [portable Noise ID](docs/noise-id.md), two people can agree which shared server gets new DMs. Older conversations stay where they started.

[![The Dusk theme in a conversation with reactions, a code sample, an unread divider and an active voice call.](docs/screenshots/chat.png)](docs/screenshots/chat.png)

<details>
<summary><strong>See phone chat, watching on a phone and the theme picker</strong></summary>

<p align="center">
  <img src="docs/screenshots/mobile.png" width="38%" alt="Phone chat with a direct route back to the call">
  &nbsp;&nbsp;
  <img src="docs/screenshots/voice-phone.png" width="38%" alt="A live picture above the room chat and call controls on a phone">
</p>

![Appearance settings with light, dark, high contrast and gradient themes](docs/screenshots/settings.png)

These are captures of the web client with sample conversations and generated video. The phone views use browser emulation.

</details>

## Try the Mac app from source

The [Apple Silicon build guide](desktop/macos/README.md) covers M1 and newer Macs running macOS 14 or later. Use a matching development server to try the menu bar call controls, screen sharing and paused viewer display.

## Host a server

Noise is open source and self-hosted. A single Rust server stores accounts, channels, messages and attachments. Friends connect to that server directly.

1. Choose a reachable Linux or Unraid host with Docker Compose, a domain, HTTPS and UDP forwarding. Calls and streams need a direct UDP route. Noise has no TURN relay.
2. Follow the [setup guide](docs/playtest.md#host-on-linux-or-unraid) using the [2.4.0-rc.1 checkout](https://github.com/jmpijll/noise/tree/v2.4.0-rc.1) and `ghcr.io/jmpijll/noise:2.4.0-rc.1`. Keep your host configuration outside the checkout.
3. Redeem the private owner invite yourself. Create separate invites for friends. [Back up the full volume](docs/playtest.md#rehearse-upgrade-backup-restore-and-rollback) before upgrading.

**Upgrading from 2.0?** Back up first and update the host and Windows clients together. The server serves the matching browser client.

## Who can see my data?

Choose a host you trust. Connections are encrypted in transit. Messages, files and media have **no end-to-end encryption**. The server operator can access stored content.

- Browser sign-ins can last up to seven days. Only enable **Remember** on a device you trust.
- If you turn on phone notifications in the installed web app, Apple, Google, Mozilla or Microsoft handles delivery. That company can see which subscription receives an alert, your server’s internet address, the time, size and urgency. The encrypted packet contains only two random codes. Your phone asks your Noise server for the names when it receives the alert and checks again when you tap. The delivery company gets no names or message text. Your phone may show names on its lock screen.
- External image and YouTube previews load automatically from the provider. You can turn previews off. GIF search uses KLIPY when enabled by the host.
- Linking a Noise ID is optional. Linked servers can associate your accounts. An encrypted ID backup restores the ID alone.
- [Hosting and networking](docs/backend.md) · [Windows capture and offline storage](docs/native-client.md) · [Report a security issue privately](SECURITY.md)

## Help improve Noise

[Report a bug](https://github.com/jmpijll/noise/issues/new/choose) · [Suggest a feature](https://github.com/jmpijll/noise/issues/new/choose) · [Roadmap](ROADMAP.md) · [Contributing](CONTRIBUTING.md)

The stable series is **2.0.x**. The **2.4.0-rc.1** public playtest is opt-in. Start with the [contribution guide](CONTRIBUTING.md), [design spec](docs/design-system/README.md) and [user journey tests](docs/testing.md).

Noise is licensed under [GPL-3.0-only](LICENSE). See [third-party notices](docs/release-notices/README.md) for bundled components.
