<img src="assets/icon.svg" width="64" height="64" alt="">

# Noise

Noise is a self-hosted voice, chat and game-sharing app. Join from Windows or a desktop Chromium browser, talk while you play, and watch two friends' games in one room.

The [server image](https://github.com/jmpijll/noise/pkgs/container/noise) is available as `ghcr.io/jmpijll/noise:1.1.1`.

**Noise v1.1.1.** Install the [Windows x64 MSI](https://github.com/jmpijll/noise/releases/latest/download/Noise-Windows-x64.msi), or open the web invite from your host. You can also choose **Host a server** on the Windows welcome screen and invite native clients on your LAN. [Joining and hosting](docs/playtest.md) · [Windows guide](docs/native-client.md) · [Browser guide](docs/backend.md#web-chat)

## Run a host on Windows with Docker

These PowerShell commands start a local host, redeem its first invite, and send a message. They require Docker Desktop and Rust 1.94 or later for the command-line client. Keep the volume across restarts. It contains the server key, membership, and channel history.

```powershell
docker build -t noise-server:dev .
cargo build --release --locked --bin noise-probe
docker volume create noise-dev-state
docker run --rm --mount source=noise-dev-state,target=/data noise-server:dev init /data/identity
$claim = docker run --rm -e NOISE_NATIVE_TRANSPORT=tcp --mount source=noise-dev-state,target=/data noise-server:dev bootstrap /data/identity 127.0.0.1:47990 | ConvertFrom-Json
docker run -d --name noise-dev -e NOISE_NATIVE_TRANSPORT=tcp -e NOISE_TCP_CONGESTION=reno -p 127.0.0.1:47990:47990/tcp --mount source=noise-dev-state,target=/data noise-server:dev
New-Item -ItemType Directory -Force ./noise-state | Out-Null
$claim.url | ./target/release/noise-probe.exe join ./noise-state/me.json Jamie
'{"area":"history","command":{"op":"send_message","channel_id":1,"client_message_id":"hello-1","body":"Game tonight?"}}' | ./target/release/noise-probe.exe call ./noise-state/me.json
'{"area":"history","command":{"op":"sync","channel_id":1}}' | ./target/release/noise-probe.exe call ./noise-state/me.json
```

The owner link is single-use. The probe saves a bearer credential in the selected file before redeeming the invite so an interrupted join can be retried. Keep that file private. The server checks channel access on each operation. Repeating a send with the same client message ID returns its original receipt. Stop and resume this instance with `docker stop noise-dev` and `docker start noise-dev`.

With web access enabled, open `/client/` to sign in or follow a browser invite to join as a guest. Send chat and attachments, join voice, share a screen, or watch two streams and choose which game's audio to hear. [Web client setup](docs/backend.md#web-chat)

On Windows, run `.\desktop\build.ps1` and open `target\release\Noise.exe` beside `noise-probe.exe` and `noise-server.exe`. The desktop client accepts a pinned native invite and connects directly to the host. [Windows client guide](docs/native-client.md)

For browser calls, enable HTTPS signaling and publish the WebRTC UDP port. An optional NVIDIA GPU image can serve a smaller SDR AV1 stream to a second viewer while the original keeps playing. [Browser setup](docs/backend.md#enable-browser-voice-and-video) · [GPU container and interoperability test](docs/backend.md#offer-viewers-a-smaller-stream)

The Windows Docker example carries Noise's pinned, encrypted native sessions over a published TCP port. The invite selects TCP for the client. Dedicated Linux hosts use UDP by default. To host for friends, publish the chosen port on a reachable interface, put the public address in the invite, and forward the same protocol on the router. Browser media has its own UDP port. [Native transport and operator settings](docs/backend.md)

## Run the relay on Windows with Docker

The calibration room isolates transport measurements from account data. This example runs a direct UDP control. Initialize a separate volume, run the relay, and export its test credentials.

```powershell
docker volume create noise-calibration-state
docker run --rm --mount source=noise-calibration-state,target=/data noise-server:dev init /data/identity
docker run -d --name noise-calibration -p 127.0.0.1:47991:47990/udp --mount source=noise-calibration-state,target=/data,readonly noise-server:dev serve /data/identity 0.0.0.0:47990
New-Item -ItemType Directory -Force ./noise-state/calibration | Out-Null
docker cp noise-calibration:/data/identity/client/. ./noise-state/calibration
./target/release/noise-probe.exe ./noise-state/calibration 127.0.0.1:47991
./target/release/noise-probe.exe ./noise-state/calibration 127.0.0.1:47991 frames 50 60
```

The short probe verifies 32 distinct datagrams. The frame probe runs two publishers at 120 scheduled frames per second with simultaneous voice markers. Run `./scripts/measure-relay.ps1` for the capped-link sweep.

To test real video, place FFmpeg and FFprobe on PATH. On a Windows PC with NVIDIA hardware AV1 encoding, run the following command. It generates two distinct 4K/120 SDR scenes, sends their encoded frames through the container and checks deadline performance at the viewer's decoder input. It then decodes the received streams and compares frame hashes. Each bandwidth profile produces a JSON report. The script runs every profile and exits with an error if any misses its targets.

```powershell
./scripts/measure-relay.ps1 -Origin Windows -Payload AV1 -Transport tcp -Profiles 25,50,100 -Seconds 60 -Repeats 3
```

For the matching Linux-bridge control, run `./scripts/measure-relay.ps1 -Origin Linux -Payload AV1 -Seconds 60 -Repeats 1`. It runs the encoder, publishers, viewer and offline decoder in a separate GPU-enabled container on the relay's bridge. The script requires Docker GPU access for this control. The host's default forwarding image runs on a CPU.

[Native client and offline chat](docs/native-client.md) · [Calibration results](docs/relay-performance.md) · [Capture-to-display benchmark](docs/media-benchmark.md) · [v1 design](docs/v1-design.md) · [Feasibility research](docs/research-notes.md)
