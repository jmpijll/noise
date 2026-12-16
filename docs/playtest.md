# Join a Noise playtest

The host owner sends each tester a private web invite. It opens the host's `/client/` page. Keep the whole link, including the part after the `#`.

**Windows.** Download [Noise-Setup.exe](https://github.com/jmpijll/noise/releases/download/v2.0.0-rc.14/Noise-Setup.exe) from the RC14 GitHub prerelease and run it. Setup installs the Microsoft Visual C++ x64 runtime and the Microsoft Edge WebView2 Runtime when they are missing, then Noise for the current Windows user; only the Visual C++ step asks for administrator rights. Setup is unsigned, so SmartScreen may stop it: choose **More info**, then **Run anyway**, after comparing its SHA-256 with `SHA256SUMS.txt` on the release page. For silent installs use the [x64 MSI](https://github.com/jmpijll/noise/releases/download/v2.0.0-rc.14/Noise-Windows-x64.msi), which needs both runtimes already installed. Open **Noise** from Start, paste the web invite under **Connect to Server** and choose a display name. Noise keeps the server in **Saved Servers** for the next launch. You can uninstall the app in Windows Settings. [Windows client guide](native-client.md)

**Web.** Open your web invite in a current desktop Chromium browser. The invite page shows the server, who invited you and how many people are online; choose a display name to join. Click a voice channel to see who is in it, then join with your microphone or listen only. The call controls let you mute, deafen, go live or watch. Choose a tab with audio to share game audio where the browser offers it. Press **Stop** in the Sharing menu to end capture. [Web client guide](backend.md#web-chat)

**Phone.** Open the web invite in your phone's browser. Chat, voice and watching work in the phone layout; going live does not, because phone browsers cannot share a screen. To keep Noise on your home screen, use **Add to Home Screen** in Safari on iOS or **Install app** in Chrome on Android.

After signing in, open **Settings** for your nickname, avatar, devices, keybinds, notifications, theme and message density. Owners set the server name and icon, manage channels, sections, icons and access, and see the server's health there. Owners and moderators can manage server invites. Use the server menu's **Switch server…** or the server rail to move between hosts. Press <kbd>Ctrl</kbd>+<kbd>K</kbd> to jump anywhere and <kbd>?</kbd> for the shortcut sheet.

### Build the Windows installer

On Windows x64, install the Rust MSVC toolchain and Visual Studio C++ Build Tools, CMake, Python 3 and WiX 4.0.6. Packaging adds the WiX Bal and Util 4.0.6 extensions from nuget.org and downloads Microsoft's Visual C++ x64 redistributable and WebView2 bootstrapper into `target/prereq` once, checking their Microsoft signatures.

```powershell
./desktop/build.ps1 -Configuration release -Test
python scripts/release-notices.py
./desktop/package.ps1 -Notices target/THIRD-PARTY-NOTICES.txt
```

The packaging command writes `target/Noise-Setup.exe`, the MSI, the portable ZIP and SHA256SUMS.txt. The MSI installs the client, native helper, local host, notices and Start menu shortcut for the current Windows user. `Noise-Setup.exe` (themed by `desktop/setup-theme`, art from `node scripts/installer-art.mjs`) links the license, installs the Visual C++ x64 runtime and the WebView2 Runtime when they are missing, then the MSI, and offers to launch Noise. To rebuild only the setup around an existing MSI, run `./desktop/package.ps1 -Msi <path to the MSI>`. Both are unsigned; compare their SHA-256 with the checksums on the release page before installing. `target/downloads` holds the setup, the MSI, their SHA256SUMS.txt and a `manifest.json` (version, and each file's name, kind, size and SHA-256) for a host to serve at `/download/`.

## Host on Linux or Unraid

The Compose file starts one server with persistent identity, chat and membership. Use the [RC14 source tag](https://github.com/jmpijll/noise/tree/v2.0.0-rc.14) with a fresh volume for 2.0. Keep your 1.x data separate. On Unraid this recipe requires the Docker Compose plugin. For a first installation, write a private `host.env` outside the checkout with the following settings, replacing the example values.

```dotenv
NOISE_PUBLIC_ORIGIN=https://noise.example.org
NOISE_RTC_PUBLIC_ADDR=203.0.113.10:47991
NOISE_WEB_BIND_IP=127.0.0.1
# Set to your reverse proxy's IP (/32) so rate limits track each client IP
# instead of sharing one bucket behind the proxy (e.g. Nginx Proxy Manager on
# a shared Docker network: `docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' <npm-container>`).
NOISE_WEB_TRUSTED_PROXIES=172.18.0.2/32
```

If the HTTPS proxy runs on a different machine, set `NOISE_WEB_BIND_IP` to the server's private LAN address and set `NOISE_WEB_TRUSTED_PROXIES` to the proxy's `/32` IP (or `127.0.0.1/32` when proxying over loopback; leave it empty if Noise serves HTTPS directly). On startup, check the host log line confirming the explicit trusted-proxy allowlist. Route the hostname through the proxy to that address on TCP 47992. Publish DNS and a trusted TLS certificate for the browser hostname. WebRTC advertises a numeric public UDP address. Update that setting and recreate the container if the WAN address changes.

```sh
docker compose --env-file ../host.env pull server || docker compose --env-file ../host.env build server
docker compose --env-file ../host.env run --rm --no-deps server init /data/identity
docker compose --env-file ../host.env run --rm --no-deps server bootstrap /data/identity noise.example.org:47990
docker compose --env-file ../host.env up -d
docker compose --env-file ../host.env ps
```

Run `init` only for an empty volume. Save the single-use owner invite privately, redeem it, and create separate friend invites. On the gateway forward UDP 47990 and UDP 47991 to the Docker host. Browser HTTPS uses the reverse proxy's existing TCP 443 route. Leave the HTTP upstream and host administration ports on the private network.

Check `https://your-host/health` and `/client/` from outside the LAN, then have two clients join the same voice room and test both directions. As the owner, **Settings › Overview & health** shows the server's own checks, and **Ask a member to test** has a friend's Windows app test the ports from their network. Room previews and the streaming extras are on by default; [Room previews and streaming v1](backend.md#room-previews-and-streaming-v1) shows how to turn either off. The desktop and browser synthetic tests cover chat, room membership and media separately. Physical microphone, display, and WAN performance depend on the participating devices and connection. Back up the entire Docker volume while the server is stopped. Keep it when updating or reverting the image.
