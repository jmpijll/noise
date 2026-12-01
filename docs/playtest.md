# Join a Noise playtest

The host owner sends each tester a private invite. A native link starts with `noise://`. A web link opens the host's `/client/` page. Keep the whole link, including the fragment following the hash.

**Windows.** Install the x64 MSI from the GitHub release. It uses .NET Framework 4.8 and the Microsoft Visual C++ x64 runtime. Setup reports a missing runtime and links to the Microsoft installer. Open **Noise** from Start, paste the native link and enter your display name. Windows saves the membership for the next launch. You can uninstall the app in Windows Settings. The membership and cached messages remain in your user profile. [Windows client guide](native-client.md)

**Web.** Open your web invite in a current desktop Chromium browser and choose a display name. Click a voice channel to join. The voice controls let you mute, deafen, share or watch. Choose a tab with audio to share game audio where the browser offers it. Press **Stop sharing** to end capture. [Web client guide](backend.md#web-chat)

After signing in, use **Settings** in the channel pane for your nickname, avatar and theme. Owners manage channels, sections, icons and access inside Settings. Owners and moderators can manage server invites. On Windows, use the far-left rail to switch saved hosts, and the **+** beneath them to join or host.

### Build the Windows installer

On Windows x64, install the Rust MSVC toolchain and Visual Studio C++ Build Tools, CMake, Python 3 and WiX 4. The project uses the .NET Framework compiler included with Windows.

```powershell
./desktop/build.ps1 -Configuration release -Test
python scripts/release-notices.py
./desktop/package.ps1 -Notices target/THIRD-PARTY-NOTICES.txt
```

The MSI installs the client, native helper, local host, notices and Start menu shortcut for the current Windows user. The playtest installer is unsigned. Compare its SHA-256 with the checksum on the release page before installing. The packaging command also produces the portable ZIP and SHA256SUMS.txt in `target/`.

## Host on Linux or Unraid

The Compose file starts one server with persistent identity, chat and membership. Use the source tag matching the release. On Unraid this recipe requires the Docker Compose plugin. For a first installation, write a private `host.env` outside the checkout with the following settings, replacing the example values.

```dotenv
NOISE_PUBLIC_ORIGIN=https://noise.example.org
NOISE_RTC_PUBLIC_ADDR=203.0.113.10:47991
NOISE_WEB_BIND_IP=127.0.0.1
```

If the HTTPS proxy runs on a different machine, set `NOISE_WEB_BIND_IP` to the server's private LAN address. Route the hostname through the proxy to that address on TCP 47992. Publish DNS and a trusted TLS certificate for the browser hostname. WebRTC advertises a numeric public UDP address. Update that setting and recreate the container if the WAN address changes.

```sh
docker compose --env-file ../host.env pull server
docker compose --env-file ../host.env run --rm --no-deps server init /data/identity
docker compose --env-file ../host.env run --rm --no-deps server bootstrap /data/identity noise.example.org:47990
docker compose --env-file ../host.env up -d
docker compose --env-file ../host.env ps
```

Run `init` only for an empty volume. Save the single-use owner invite privately, redeem it, and create separate friend invites. On the gateway forward UDP 47990 and UDP 47991 to the Docker host. Browser HTTPS uses the reverse proxy's existing TCP 443 route. Leave the HTTP upstream and host administration ports on the private network.

Check `https://your-host/health` and `/client/` from outside the LAN, then have two clients join the same voice room and test both directions. The desktop and browser synthetic tests cover chat, room membership and media separately. Physical microphone, display, and WAN performance depend on the participating devices and connection. Back up the entire Docker volume while the server is stopped. Keep it when updating or reverting the image.
