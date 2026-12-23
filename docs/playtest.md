# Join or host Noise

Ask the person running your server for a private invite. It opens the host's `/client/` page. Keep the whole link, including the part after the `#`.

**Windows.** Download [Noise-Setup.exe](https://github.com/jmpijll/noise/releases/download/v2.3.0/Noise-Setup.exe) from the 2.3.0 public playtest and run it. Setup installs the Microsoft Visual C++ x64 runtime and the Microsoft Edge WebView2 Runtime when they are missing, then Noise for the current Windows user; only the Visual C++ step asks for administrator rights. Setup is unsigned, so SmartScreen may stop it: choose **More info**, then **Run anyway**, after comparing its SHA-256 with `SHA256SUMS.txt` on the release page. For silent installs use the [x64 MSI](https://github.com/jmpijll/noise/releases/download/v2.3.0/Noise-Windows-x64.msi), which needs both runtimes already installed. Open **Noise** from Start, paste the web invite under **Connect to Server** and choose a display name. Noise keeps the server in **Saved Servers** for the next launch. You can uninstall the app in Windows Settings. [Windows client guide](native-client.md)

**Mac.** Download [Noise for Apple Silicon](https://github.com/jmpijll/noise/releases/download/v2.3.0/Noise-macOS-arm64.zip) on macOS 14 or later with an M1 or newer chip. Open the ZIP, drag Noise to Applications and launch it there. Paste your HTTPS invite or server address. Use the menu bar to mute or leave the call. Closing the window keeps the call connected. Ask your host to update to 2.3.0 for the Mac controls and paused stream view. [Mac guide](../desktop/macos/README.md)

> [!IMPORTANT]
> **Still on a 1.x server?** Do not install Noise 2.x until your host moves to 2.x—even if the 1.4.4 update check offers a newer GitHub release. 2.x clients cannot connect to 1.x servers, and the 1.x and 2.x MSIs share an upgrade code so Windows Installer blocks downgrades. To return to 1.x on Windows, close Noise, optionally back up `%LOCALAPPDATA%\Noise\desktop.json`, uninstall Noise 2.x in **Windows Settings › Apps › Installed apps**, and reinstall your saved 1.x installer (such as `v1.4.4`).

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

### Offer the Mac app from your server

The Mac browser checks your server’s download manifest before offering the app in Settings or at the first Go live. To offer it, copy the release’s `manifest.json` and every listed file into your configured `NOISE_DOWNLOADS_DIR`. Include `Noise-macOS-arm64.zip` unchanged. Check the files against the release’s `SHA256SUMS.txt` before serving them. Hosts without a download directory can share the [release page](https://github.com/jmpijll/noise/releases/tag/v2.3.0) directly.

## Host on Linux or Unraid

The Compose file starts one server with persistent identity, chat and membership. For the public playtest, use the [2.3.0 source tag](https://github.com/jmpijll/noise/tree/v2.3.0) with a fresh volume for a new server. Back up existing 2.x data before upgrading. Existing 2.x playtest hosts keep the default `noise` project, `noise_state` volume and `47990`/`47991`/`47992` ports unchanged. On Unraid this recipe requires the Docker Compose plugin. For a first installation on a clean host, write a private `host.env` outside the checkout with the following settings, replacing the example values.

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

### Run 2.0 alongside a pinned 1.x server

Both Noise 1.x (`v1.4.4`) and Noise 2.0 default to Compose project `noise`, named volume `noise_state`, service `server` and host ports `47990/udp`, `47991/udp` and `127.0.0.1:47992/tcp`. Replacing a 1.x checkout's `compose.yaml` in place causes immediate downtime even though 2.0 refuses 1.x data without modifying it.

To keep your 1.x server running with its data untouched while standing up 2.0 in parallel:

1. Leave your 1.x checkout pinned to its 1.x image (for example `ghcr.io/jmpijll/noise:1.4.4`) and keep a verified offline backup of its data volume.
2. Check out the 2.0 tag into a **separate directory** and create a separate `host-v2.env` outside it with an isolated Compose project, fresh state and distinct host ports:

```dotenv
COMPOSE_PROJECT_NAME=noise2
# Leaving NOISE_STATE_STORE unset creates a fresh named Docker volume (noise2_state)
# separate from 1.x's noise_state. Or set NOISE_STATE_STORE=/srv/noise2/data for a
# dedicated empty host bind directory.
NOISE_NATIVE_PORT=48990
NOISE_RTC_PORT=48991
NOISE_WEB_PORT=48992
NOISE_WEB_BIND_IP=127.0.0.1
NOISE_PUBLIC_ORIGIN=https://noise2.example.org
NOISE_NATIVE_PUBLIC_ADDR=noise2.example.org:48990
NOISE_RTC_PUBLIC_ADDR=203.0.113.10:48991
NOISE_WEB_TRUSTED_PROXIES=172.18.0.2/32
NOISE_DEPLOYMENT=compose:server:../host-v2.env
# If running multiple Noise stacks on the same external proxy network with
# compose.proxy.yaml, set a distinct alias:
# NOISE_PROXY_ALIAS=noise2-server
```

3. Before starting anything, confirm isolation with `docker compose --env-file ../host-v2.env config`: verify the rendered project name is `noise2`, the volume is `noise2_state` (or your dedicated bind path, **not** `noise_state`), and the published host ports are `48990`, `48991` and `48992`.
4. Forward UDP `48990` and UDP `48991` to the Docker host, point a separate HTTPS hostname (`noise2.example.org`) at TCP `48992` (or `noise2-server:8080` when using `compose.proxy.yaml`), then initialize and bootstrap using the alternate native port:

```sh
docker compose --env-file ../host-v2.env pull server
docker compose --env-file ../host-v2.env run --rm --no-deps server init /data/identity
docker compose --env-file ../host-v2.env run --rm --no-deps server bootstrap /data/identity noise2.example.org:48990
docker compose --env-file ../host-v2.env up -d
```

Warn members before cutover that Noise 2.0 requires matching 2.0 Windows clients (or browsers) and keep the pinned 1.x stack and Windows 1.x return path available until the migration is verified.

#### Returning a 1.x server after an accidental in-place 2.0 start

Because Noise 2.0 refuses 1.x data on startup without modifying `noise_state`, if a 1.x checkout was accidentally updated to 2.0 and started in place:

```sh
docker compose --env-file ../host.env stop server
git checkout v1.4.4
docker compose --env-file ../host.env up -d server
```

Confirm `compose.yaml` (and `NOISE_IMAGE` in `../host.env`, if set) targets your pinned 1.x image (for example `ghcr.io/jmpijll/noise:1.4.4`), then verify `/health`, `/client/` and login. Your 1.x `noise_state` volume was never modified.

### Rehearse upgrade, backup, restore and rollback

For an automated rehearsal, cache both server images and `busybox:latest` locally and install Chrome or Edge. This example tests RC18 and 2.0.0. Replace the destination image and expected version when testing another build.

```sh
node scripts/rehearse-compose-upgrade.mjs \
  --from ghcr.io/jmpijll/noise:2.0.0-rc.18 --expect-from 2.0.0-rc.18 \
  --to ghcr.io/jmpijll/noise:2.0.0 --expect-to 2.0.0 \
  --require-voice-rtp --report ../noise-rehearsal.json
```

The script creates a unique Compose project and disposable populated volume, verifies the upgrade, rollback and restore, then removes its resources. All ports default to loopback. If WebRTC cannot use loopback, add `--rtc-ip auto` on an isolated network to bind the temporary voice UDP port to a local network interface. Web and native control stay on loopback. Check the report for two-way audio after each restart.

For a manual rehearsal, follow the steps below.

Before moving a live host from an earlier 2.0 candidate (or promoting 2.0 stable), rehearse the full backup, upgrade, restore and rollback loop on isolated storage—never on your live `noise_state` volume and never using the live host's `noise:rollback` tag.

1. In a separate checkout directory, create `../host-rehearsal.env` with `COMPOSE_PROJECT_NAME=noise-rehearsal`, distinct host ports (`NOISE_NATIVE_PORT=49990`, `NOISE_RTC_PORT=49991`, `NOISE_WEB_PORT=49992`), `NOISE_IMAGE=ghcr.io/jmpijll/noise:2.0.0-rc.18`, and `NOISE_DEPLOYMENT=compose:server:../host-rehearsal.env`.
2. **Verify isolation before running any container or volume command** (pass `-p noise-rehearsal` explicitly on every rehearsal command):

```sh
docker compose -p noise-rehearsal --env-file ../host-rehearsal.env config | grep -E 'name:|image:|published:'
```

   Confirm the rendered project is `noise-rehearsal`, the volume is `noise-rehearsal_state` (**not** `noise_state`), and the published ports are `49990`, `49991` and `49992`. Do not proceed if `noise` or `noise_state` appears.
3. Initialize, bootstrap, start and populate realistic state on RC18 (`docker compose -p noise-rehearsal --env-file ../host-rehearsal.env ...`): redeem the owner invite, create a custom role and a private channel restricted to that role, join a second member, post chat messages, upload and download a file attachment, and verify two-client voice. Save a checkpoint on **Settings › Overview & health**.
4. Pin the running rehearsal image under a dedicated per-project tag **`noise-rehearsal:rollback`** (never `noise:rollback`, which Owner Health uses on the live Docker host), stop the rehearsal container, create an archive matching Owner Health's exclusions, and verify it with `noise-server restore --check`:

```sh
docker tag "$(docker inspect -f '{{.Image}}' "$(docker compose -p noise-rehearsal --env-file ../host-rehearsal.env ps -aq server)")" noise-rehearsal:rollback
docker compose -p noise-rehearsal --env-file ../host-rehearsal.env stop server
docker run --rm --volumes-from "$(docker compose -p noise-rehearsal --env-file ../host-rehearsal.env ps -aq server)" \
  -v "$PWD:/backup" busybox tar czf /backup/noise-data-2.0.0-rc.18.tgz -C /data \
  --exclude 'identity/host.lock' --exclude 'identity/admin.port' \
  --exclude 'identity/launcher.lock' --exclude 'identity/host.log' \
  --exclude 'identity/.pre-restore-*' --exclude 'identity/.restore-*' \
  --exclude 'identity/.health-probe*' --exclude 'identity/client/.restore-write-probe-*' \
  identity
NOISE_IMAGE=noise-rehearsal:rollback docker compose -p noise-rehearsal --env-file ../host-rehearsal.env \
  run --rm --no-deps -v "$PWD:/backup:ro" server \
  restore /data/identity /backup/noise-data-2.0.0-rc.18.tgz --check
```

5. Upgrade the rehearsal stack by setting `NOISE_IMAGE=ghcr.io/jmpijll/noise:2.0.0` in `../host-rehearsal.env` and running:

```sh
docker compose -p noise-rehearsal --env-file ../host-rehearsal.env up -d --pull always server
```

   Confirm owner login, role visibility on the private channel, chat history, attachment download, and voice after restart.
6. Rehearse rolling back and restoring the pre-upgrade archive to `noise-rehearsal:rollback`:

```sh
NOISE_IMAGE=noise-rehearsal:rollback docker compose -p noise-rehearsal --env-file ../host-rehearsal.env \
  run --rm --no-deps -v "$PWD:/backup:ro" server \
  restore /data/identity /backup/noise-data-2.0.0-rc.18.tgz --check \
  && docker compose -p noise-rehearsal --env-file ../host-rehearsal.env stop server \
  && NOISE_IMAGE=noise-rehearsal:rollback docker compose -p noise-rehearsal --env-file ../host-rehearsal.env \
    run --rm --no-deps -v "$PWD:/backup:ro" server \
    restore /data/identity /backup/noise-data-2.0.0-rc.18.tgz \
  && NOISE_IMAGE=noise-rehearsal:rollback docker compose -p noise-rehearsal --env-file ../host-rehearsal.env \
    up -d --wait --pull never --no-build server
```

   To keep RC18 across later restarts (so a future `up` does not silently re-upgrade), reset `NOISE_IMAGE=ghcr.io/jmpijll/noise:2.0.0-rc.18` in `../host-rehearsal.env`. Re-verify owner login, role visibility, chat history, attachments and voice after rollback, and confirm `restore` preserved the replaced state under `/data/identity/.pre-restore-*` rather than deleting it.
7. Clean up the rehearsal container, named rehearsal volume, and rollback tag explicitly (avoid `down -v`):

```sh
docker compose -p noise-rehearsal --env-file ../host-rehearsal.env down
docker volume rm noise-rehearsal_state
docker rmi noise-rehearsal:rollback
```

### Stable `latest` promotion gate

Pushing a version tag (`v*`) builds and pushes only the versioned image (`ghcr.io/jmpijll/noise:<version>`) via **Publish server image** (`.github/workflows/server-image.yml`), which refuses to overwrite an already-published tag and never moves `ghcr.io/jmpijll/noise:latest`.

To prevent 1.x Windows updaters (which poll GitHub `/releases/latest`) from offering 2.0 before operator sign-off, publish a stable GitHub release with **`--latest=false`** (`gh release create v2.0.0 ... --latest=false`, or uncheck **Set as the latest release**).

**One-time GitHub repository prerequisite:** create a **`production`** GitHub Environment with:

- **Required reviewers** configured,
- **Prevent self-review** off while the project has one maintainer. The maintainer can approve their own deployment. Record agent checks separately from the GitHub approval and enable independent review when another maintainer is available.
- **Deployment branches and tags** restricted to `v*` tags, and
- Environment variable **`NOISE_PRODUCTION_GATE=enabled`** set on the `production` environment.

Without that environment variable, the `promote` job fails closed even if GitHub auto-creates an unprotected `production` environment.

Promoting a stable release requires manually dispatching **Promote stable server image** (`.github/workflows/promote-latest.yml`) **on the exact `vX.Y.Z` tag ref** with `release_tag` and the exact `sha256:...` `image_digest` reported by **Publish server image**. Before requesting operator approval on `production`, the `verify` job checks that:

- the tag is a stable `vX.Y.Z` release (never an RC or prerelease) and matches the dispatched tag ref,
- the tagged tree's `Cargo.toml` (`version` and empty `desktop_prerelease = ""`), `compose.yaml` image defaults, `WINDOWS_SETUP_RELEASE`, both `src/browser/index.html` fallback links, and `scripts/test-rc10-ui.mjs` all match `vX.Y.Z`,
- the GitHub release is published, non-draft, non-prerelease, **not yet marked Latest**, and includes `Noise-Setup.exe`, `Noise-Windows-x64.msi` (with MSI `ProductVersion` `<version>.1000`), matching `SHA256SUMS.txt`, and `<tag>.png` matching the tagged tree,
- the latest tag-push **Tests** run (`linux`, `windows`, `concurrency`) and **Publish server image** (`publish`) succeeded on the exact same commit SHA with no incomplete tag-push runs remaining, and
- the registry tag's manifest digest and OCI `version`, `revision` and `source` labels match the verified tag and revision.

Only after operator approval on `production` (and verifying `NOISE_PRODUCTION_GATE=enabled` and no digest drift) does the `promote` job push `ghcr.io/jmpijll/noise:latest` from the exact immutable digest and then mark the GitHub release **Latest**.
