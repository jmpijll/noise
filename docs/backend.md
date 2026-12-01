# Running the Noise backend

Use `noise-server host <state-dir> <ip:port>` for a member server. The default container command binds UDP 47990 on IPv6 and IPv4. The host opens a second, ephemeral loopback-only QUIC socket for the operator. A running host holds an exclusive lock on the state directory. The `serve` subcommand starts a separate calibration room using test credentials. Product channels accept individual sessions.

## Online members and voice rooms

The authenticated `online_members` account request renews presence for one open client and returns the server-wide roster. Each person appears once, including people using text chat or listen-only voice. Owners and moderators have their own groups. Other members appear under their earliest-created assigned role, or **Members**. The host checks private-channel access separately before returning room participants. Clients send `leave_workspace` on an explicit disconnect. An interrupted client's presence expires after 90 seconds, and a host restart clears presence.

## Host identity and native invites

Run `init` once on a new directory. Run `bootstrap <state-dir> <reachable-host:port>` to receive a private, single-use owner link. Redeem it before its 24-hour expiry. Repeating bootstrap before redemption replaces the old claim. After the owner joins, use the owner's account to invite other people. Keep local dev credentials in the ignored `noise-state` directory. Use a writable volume with UID 10001 for a container host. An existing Linux bind mount must allow this UID to read and write the state directory.

The native link has the form `noise://host:port/join#<SHA-256-SPKI-hex>.<invite-token>`. The client pins the TLS 1.3 public key and requires the `noise/1` application protocol before sending a bearer secret. A renewed certificate can use the same key. Replacing the key requires distributing fresh pins. Previously initialized state directories retain their keys. Rebuild older calibration clients to negotiate the current application protocol.

Use a fixed published port for reusable invites. When the server moves, the CLI accepts an updated address while checking the saved pin, for example `noise-probe call ./noise-state/me.json example.org:47990`. For an external test, open the native invite from another network and try the call and media path. A host behind carrier-grade NAT can use reachable IPv6, another friend's PC, or a VPS.

### Native transport on Windows Docker Desktop

For a host behind Docker Desktop's port publisher, set `NOISE_NATIVE_TRANSPORT=tcp` on both `bootstrap` and `host`, and publish `47990/tcp`. The `check` command uses the host's public transport. Running it with `docker exec` inherits the container setting. Local `admin` commands use the operator's loopback socket with either public transport. [Windows quick start](../README.md#run-a-host-on-windows-with-docker)

For the Windows Docker Desktop setup, also set `NOISE_TCP_CONGESTION=reno` on the host container. This improved delivery of the first large keyframes through its published TCP port. It applies to the Linux listener and the sockets it accepts. The default, `system`, inherits the kernel's congestion control. Use that default for direct Linux deployments unless measurements on their network justify a change. [Cold-start results](relay-performance.md)

The invite path `/join?transport=tcp` selects length-prefixed encrypted Noise packets over TCP. The client verifies the server's pinned public key. Joining saves the transport alongside the server address and session. Accounts issuing invites on a TCP server pass that setting on to their friends. Existing `/join` links and membership files without a transport field use UDP. If a host changes transports, redistribute its new invite links. Returning members can reuse their saved sessions by setting `NOISE_NATIVE_TRANSPORT=tcp` for their client command.

The host enables one native transport at a time. HTTP(S) is still opt-in, and browser WebRTC traffic still requires its own UDP port. TCP delivers bytes in order, so a lost segment on a WAN can delay later video on that connection. The performance measurements apply to the capped Docker Desktop route on the test PC. [Transport measurements](relay-performance.md)

For native client developers, each Quinn endpoint opens one outer TCP socket per server address. The native member probe opens one receiving endpoint per watched game and another for call audio. This lets two first keyframes and a spoken callout make progress independently. Each connection authenticates to the same voice channel with the member's session, which gets one share of the server's bandwidth. Publishers and background file transfers also have their own endpoints. The browser gateway and GPU rendition workers use local UDP inside the host.

## Accounts and channels

The native device store syncs authorized history over the pinned member connection, including when web access is off. [Offline chat, native audio and client integration](native-client.md)

After running the [quickstart](../README.md), this PowerShell example issues an invite that expires in two hours and allows three new members. Anyone receiving the resulting URL can redeem it subject to those limits. Pass the URL privately.

```powershell
$expiry = [DateTimeOffset]::UtcNow.AddHours(2).ToUnixTimeSeconds()
@{area="account"; command=@{op="create_invite";expires_at=$expiry;max_uses=3}} | ConvertTo-Json -Compress | ./target/release/noise-probe.exe call ./noise-state/me.json
```

Members can upgrade a guest session with `upgrade` and sign in on another device. The bootstrap owner can administer the server before that upgrade. A regular guest needs an account to mint invites. Previewing a link is safe to repeat. Joining with the same client-generated secret reuses the original membership.

The owner can appoint moderators, create roles, and grant those roles access to individual channels. Moderation powers let someone remove members and revoke invites. Reading private history or joining its media requires a channel role, including for the owner. Only the owner changes moderators. Removing a member revokes their sessions and invites and releases their username. Existing authored messages stay in history under their original member ID.

Password recovery accepts a personal recovery code or a one-time operator-issued reset. Both paths revoke previous sessions. The server closes affected media connections before acknowledging recovery or role removal. An old recovery-invalidated session receives `unauthenticated`. A session active at member removal subsequently receives `member_removed`. Clients can distinguish a confirmed removal from a network error.

## Native command interface

The native client opens a bidirectional QUIC stream, writes one UTF-8 JSON request, finishes its sending side, then reads one JSON reply through FIN. A successful response contains `ok: true` and `result`. A failure contains `ok: false` and a stable error code. Each direction allows up to 128 KiB. A connection can make successive requests. The CLI's `call` command supplies the saved session. Its `rpc <pin> <ip:port>` command accepts the full envelope from standard input.

```json
{"session":"<member token>","request":{"area":"history","command":{"op":"sync","channel_id":1,"after_seq":0,"after_change_seq":0}}}
```

| Area | Operations |
| --- | --- |
| `account` | Preview or redeem invites, upgrade, sign in or out, recover, create or revoke invites, manage members, roles and channel grants, list channels, and check access. IPv4, bracketed IPv6, and DNS names are accepted in native links. |
| `history` | Send text, look up a delivery receipt, sync a page, stage or abort an upload, append or download a chunk, delete an authored message, and get the storage policy. |
| `presence` | Supply `{"channel":2}` as the command. The response identifies members with a live media connection and lists published track IDs, kinds and owners visible in that voice channel. |
| `media` | Supply `{"channel":2,"role":{"kind":"watch","tracks":[1,2]}}` or use an `audio` or `video` role with a single `track`. After admission this connection carries media and binary media controls. |
| `rtc` | Exchange a browser SDP offer for an answer on a host with WebRTC enabled. |
| `rendition` | Request a lower-resolution AV1 track on a GPU-enabled host. The viewer needs access to the source voice channel. |

Default channel 1 is text and channel 2 is voice. Live sessions can change subscriptions, pause with an empty set, and ask the publisher for a keyframe. One publication owns each track ID in a channel. Voice uses QUIC datagrams. Video uses a separate, deadline-limited stream for each encoded frame. Viewer sends have a bounded number of slots. A slow receiver can miss a frame while others continue.

Set `NOISE_VIDEO_BUDGET_KBPS` to the decimal video **payload** budget remaining after allowing for voice, transport overhead, and other traffic. Native frame publishers call `control::video_target` with their desired rate to refresh the encoder target. The allocator shares capacity among signed-in devices across their tracks and channels. It accounts for each copy forwarded to a viewer and excludes the transcoder's local input. A 50,000 kbps target becomes 37,500 kbps when two viewers share a 75,000 kbps video budget and returns to 50,000 when one leaves. Without a configured budget the native query returns the requested rate. The operator supplies the uplink estimate.

Operators with a measured total uplink can supply `NOISE_SERVER_UPLOAD_KBPS`. The host reserves 10% and allocates the remainder to video. For a 75,000 kbps uplink this gives two viewers a 33,750 kbps grant on one shared 50,000 kbps stream. When both settings are present, the explicit payload budget applies and must fit within the declared total. The settings control encoder grants. Traffic shaping is configured separately. The publisher's authenticated presence response includes `requested_kbps`, `effective_kbps`, and a `limiting_reason` of `server_upload` or `no_viewers` when applicable.

### Select game sound independently of microphones

A native audio publisher can add `"audio_source":{"kind":"microphone"}` to its media role, or `"audio_source":{"kind":"game","video_track":21}` for a game's stereo track. Browser publishers use the same optional field on the published audio m-line in the signaling track map. A publisher can check `media_audio_sources` in the authenticated `whoami` response before sending this field to an older host.

Presence and watch admission identify declared audio tracks with `audio_kind`. Video descriptions include `game_audio_track`, resolved only against a live audio publisher in the same channel and authenticated publishing session. A lower server rendition inherits the original video's association. Legacy game-audio publishers may join before video. Native process and system capture use a generation-bound publisher and require an active original video from the same signed-in session. Its audio role adds "video_generation" alongside "audio_source". The host returns "bound_game_video" with the accepted track and generation. Capture starts after the client verifies that reply. The audio follows an in-place video resize and closes on video departure. Reusing a track requires starting a new audio publisher. When an association is unavailable this field is null. Legacy audio has unspecified purpose. To switch games, keep both video IDs and the desired microphone IDs in the receiving subscription, replacing only the game-audio ID. Native clients can deserialize presence into `client::playback::PlaybackCatalog` and use `subscribe` on the viewer connection. Refresh the catalog when the set of live publishers changes.

### Native Windows capture

On the application's UI thread, call `window_capture::selected::SelectedSource::pick(owner_hwnd)` on a Share gesture. Await it while the UI continues pumping messages. Windows returns the selected item or the user dismisses the picker. [Windows screen capture](https://learn.microsoft.com/en-us/windows/apps/develop/media-authoring-processing/screen-capture)

With `windows-capture,native-nvidia`, call `selected.publish(&login, channel, track, settings, stop_receiver)` to stream the selected item. Choose `window_capture::share::CaptureColor::Sdr` for BGRA8 capture or `Hdr` for linear scRGB input converted to 10-bit PQ AV1. The signed-in publisher follows host bitrate grants and pauses encoding with no viewers. It schedules the latest captured texture at the configured frame rate, repeats stationary content with advancing RTP timestamps, and emits a keyframe on request. `ShareReport` counts slots using fresh or retained textures and slots skipped under load. On resize, the publisher drains outstanding sends, updates the dimensions on its existing authenticated publication, and sends a fresh keyframe. Viewers stay subscribed to the same generation and RTP clock. A host lacking in-place format updates reports an error. Ending the share releases its bound viewers. Send `true` through the stop channel to end the share.

For direct surface processing, `SelectedSource::start` and `start_hdr` expose frames on the capture worker. Use `SelectedCapture::encoder_size` for the output geometry. Native-size windows within 3840×2160 keep their original pixels, with an odd final column or row cropped for 4:2:0. Wider or taller sources, including portrait monitors, fit proportionally inside that envelope with even output dimensions. Bilinear resizing runs on the capture GPU, in scRGB linear light for HDR. `client::publish::Av1Publisher::join` and `send_frame` expose the pinned media connection and deadline-bound native AV1 envelope.

### Windows HDR and SDR viewer output

On the native NVIDIA backend, `PresentationConfig::color` selects `Pq2020` or `PqToSdr709` for a PQ source. Attach each viewer's decoder using `Device::open_hdr_presented`. The PQ viewer locates an attached output on its adapter with HDR active and at least ten bits per colour channel. It renders into an RGB10A2 flip-model swap chain, checks DXGI presentation support and sets the BT.2020 / ST 2084 colour space. The SDR viewer renders into its own BGRA8 / BT.709 swap chain. Both use the full-resolution decoded P016 surfaces.

Run `./scripts/test-native-playback.ps1 -MixedHdr -MixedPresentation Both` to exercise the two authenticated viewers. On a desktop running in SDR mode, `-MixedPresentation Sdr` exercises the SDR viewer's swap chain alongside the PQ decoder's independent GPU readback. `dxgi_timing` counts every eligible source tick, including missing pictures, against a 75 ms deadline at successful DXGI `Present` return. It also reports the longest gap from watch request through sample end. `backbuffer_color` checks six RGB patches per matched picture against the decoded source. Physical scanout requires an optical measurement.

## History, storage and reconnect

Generate a stable `client_message_id` before sending. Retrying a committed send returns its receipt. Deletion, expiry, and compaction of the change log preserve a compact receipt to prevent an old retry from posting again. Sync returns paginated messages, deletion cursors, and known retention expiries. A stale cursor returns `snapshot_required`, which tells the client to rebuild its authorized snapshot.

Stage a file with `start_upload` and a stable `client_upload_id`. Append sequential base64 chunks of up to 64 KiB raw. An identical retry at the same byte offset is safe. Include completed `upload_ids` in `send_message`. The server commits the message, attachments and receipt in one transaction and reauthorizes each download. The default file limit is 64 MiB, the total payload limit is 1 GiB, and retention is indefinite. The host can adjust these defaults. At the limit the server preserves existing content and rejects new payloads that would exceed it. Allow additional disk space for SQLite indexes, receipts, and the write-ahead log.

An unfinished file reserves its declared size. Removing a member releases their staging reservations immediately. Losing the last role that grants a private channel releases that member's reservations in that channel. If a completed upload fails its declared SHA-256 check, begin that file again with `start_upload`. Other staged files can still be used with the same pending message.

On `check_channel` send `channel_id` and `kind` (`text` or `voice`). The response includes a server verification timestamp and a private-channel offline deadline 24 hours later. A client must enforce that deadline and any earlier known message expiry locally. The Windows and browser cache budgets, eviction, local outbox, and one-hour review threshold are client responsibilities. [Offline design](v1-design.md#offline-history-and-queued-sends)

### Web chat

Open `/client/` on an enabled HTTPS or loopback listener. Sign in with an existing server account, follow a browser invite, or paste a native invite for the same host. A new guest chooses a display name. The browser remembers the guest across restarts. Signing out clears that credential. An account login lasts for the tab’s session. A guest can register the same membership under a username and save its recovery key. Owners and accounts with invite permission can copy a link with an expiry and a maximum number of uses.

The channel list shows the text and voice channels this member can access. Click a voice channel to join, then use the voice controls to mute, deafen or leave while continuing to chat. Share a window or tab with the browser picker, watch up to two streams, and select one for game audio. The settings gear opens profile, themes, and media preferences. Channel and access management are available to owners, and server invite management is available to owners and moderators. Media requires the host's [WebRTC listener](#enable-browser-voice-and-video).

To exercise the client against a disposable Linux container, run the commands below on the Windows Docker Desktop test host. The test drives three headless browser profiles using generated moving pictures and tones. It also checks single-use invite retry, a mismatched fingerprint, account upgrade, attachments, offline message delivery after reconnect, guest restore and sign-out.

```powershell
docker build --target relay -t noise-relay:client-rc .
node scripts/test-web-rooms.mjs noise-relay:client-rc
```

### Browser history and outbox

An enabled web listener serves the storage module at `/offline.mjs`. A previously loaded tab can read and compose offline. Opening a new tab or reloading requires the host. Serve the app and module from the same trusted HTTPS origin or loopback. Pass the current Noise session token when opening the store.

```js
import { NoiseOffline } from '/offline.mjs';

const store = await NoiseOffline.open(sessionToken);
const { locked, messages, lastSync } = await store.history(channelId);
const queuedId = await store.queue(channelId, messageText, selectedFiles);
```

The first background sync starts when the store opens. Further syncs run on reconnect, after queueing, and every 30 seconds while the tab is connected. Call `await store.sync()` for an explicit refresh. Listen for `change` to reread an open view and release expired attachments and previews. `syncerror` carries the failure in `event.detail`. A message attachment's `blob` holds its offline bytes when available. Dates in `lastSync` are Unix milliseconds.

IndexedDB scopes retained content and queued originals by origin, host identity and membership. `usage()` reports aggregate and current-membership cache usage. `setBudget(bytes)` adjusts the 250 MB origin default. Eviction removes older downloaded files before text and filenames. The separate outbox keeps the author's file bytes. If browser storage still cannot accept a queued item, `queue()` rejects.

`outbox()` returns queued items and their states. An automatically retryable item is `pending`. An item needing explicit review is `review`, a rejected item is `failed`, and an item whose channel permission was removed is `failed_access`. Call `flush(id)` to confirm a reviewed send, or `discard(id)` to remove the original. Receipt checks precede retries. After password recovery call `signIn(newToken)`; undelivered items go to review. A new login to another membership uses its own store.

For sign-out, `pauseSignOut()` pauses sends and returns the items available to copy or save. Cancel with `pauseSignOut(false)`. `confirmSignOut()` clears that membership on the device and invalidates other open tabs' store handles. Its result includes `remoteRevoked`, which is false if the host could not confirm termination. A signed-out token cannot reopen its local data. Call `close()` when disposing of an ordinary tab; this preserves local data for the next authenticated session.

Verify with `cargo build --locked --bin noise-server` followed by `node scripts/test-browser-offline.mjs`. The test uses a temporary host and a fresh headless Chromium profile with GPU acceleration disabled.

## Operator commands

To run the bundled host as a Windows background process, initialize its state and bootstrap the owner invite once. Keep the invite private. Use `host-start` to start the host or reconnect to an already running instance that uses that directory. These commands work with HTTP and HTTPS disabled.

```powershell
noise-server init "$env:LOCALAPPDATA\NoiseHost"
noise-server bootstrap "$env:LOCALAPPDATA\NoiseHost" example.org:47990
noise-server host-start "$env:LOCALAPPDATA\NoiseHost" 0.0.0.0:47990
noise-server host-status "$env:LOCALAPPDATA\NoiseHost"
noise-server host-stop "$env:LOCALAPPDATA\NoiseHost"
```

`host-start` returns JSON after the authenticated local operator socket responds. The result includes `started`, the actual listeners and the host process ID. A second launcher reads the existing configuration. To change listeners or environment settings, stop the host before starting it with the new settings. Closing the controlling shell leaves the host running. Host output goes to `host.log` in the private state directory. `host-status` reports `running` or `stopped`; an unreachable operator socket on a locked directory produces an error. `host-stop` requests shutdown and waits for the host to release its state directory. A stopped host can be restarted with the same identity, port, memberships and history.

The operator CLI reads its authority from the private state directory and talks to the local control socket. To set a 128 MiB file limit and a 10 GiB payload budget on a running container, use the following command. A positive `retention_secs` enables age-based expiry retroactively. Zero restores indefinite retention.

```powershell
'{"op":"set_storage","max_file_bytes":134217728,"max_total_bytes":10737418240}' | docker exec -i noise-dev noise-server admin /data/identity
docker exec noise-dev noise-server check /data/identity 127.0.0.1:47990
```

Run `'{"op":"status"}' | docker exec -i noise-dev noise-server admin /data/identity` to read the bound native, HTTP, HTTPS and WebRTC addresses, the native transport, and current storage usage and limits. Disabled listeners have a null address. For direct HTTPS the report includes the common validity interval of the loaded certificates (Unix seconds) and whether the current host clock is inside that interval. Behind a TLS-terminating reverse proxy, check the certificate on the proxy. The reported listener addresses describe the host's own network namespace. Test public reachability from another connection.

Other operator operations include `list_members`, `issue_reset` and `revoke_sessions`. An issued reset code is a bearer secret and expires after 24 hours. The container health check makes a pinned QUIC request to the native listener.

## Enable browser control

The host can expose accounts, history, attachments and presence at `POST /api/v1/request`. Send the native JSON envelope with `Content-Type: application/json`. Enabled web listeners also answer `GET /health`.

Password operations on both transports share two hashing slots. Each connecting IP can make a burst of 12 attempts, then one more every five seconds. Behind a reverse proxy this limit applies to the proxy's socket address. A caller receiving `rate_limited` can retry after five seconds, and should keep its existing signed-in session.

* **Direct HTTPS.** Set `NOISE_WEB_HTTPS_ADDR=0.0.0.0:8443`, `NOISE_WEB_TLS_CERT=/certs/fullchain.pem`, and `NOISE_WEB_TLS_KEY=/certs/privkey.pem`. Mount the certificate directory read-only with files readable by UID 10001, and publish the TCP port. For a domain, set `NOISE_WEB_ORIGINS` to the browser-visible origin including its port, such as `https://noise.example.org:8443`. The host reads the files on startup. Arrange a restart after renewal.
* **Self-signed HTTPS.** Run `noise-server web-cert <new-private-directory> <hostname-or-IP>`. Set the HTTPS variables to the resulting `cert.pem` and `key.pem`. The certificate covers the specified name for one year. Browsers show a trust warning until the client trusts it. Distribute the public certificate through a trusted channel and keep the private key on the host.
* **Restarting with HTTPS enabled.** Noise checks the validity dates of every certificate in the configured PEM chain before opening the listeners. Startup reports the first expired or future-dated certificate and its chain position (leaf is zero). Install the renewed chain and key, or correct the host clock, then restart. The client still checks its trust chain and the name or IP in the invite.
* **Trusted public IP without a domain.** Certbot supports `certbot certonly --preferred-profile shortlived --standalone --ip-address <public-IP>`. HTTP-01 requires reachable TCP 80. IP certificates last 160 hours. Enable automatic renewal, have a deploy hook refresh the readable PEM files and restart Noise, and check validity when starting an intermittent host. Public issuance and renewal require a reachable address and remain unverified on this bench. [Certbot setup](https://www.eff.org/deeplinks/2026/03/certbot-and-lets-encrypt-now-support-ip-address-certificates) · [Certificate lifetime](https://letsencrypt.org/2026/01/15/6day-and-ip-general-availability)
* **Nginx Proxy Manager.** Put the proxy and Noise on a shared Docker network. Set `NOISE_WEB_HTTP_ADDR=0.0.0.0:8080` and the exact public HTTPS origin in `NOISE_WEB_ORIGINS`. Point the domain at the proxy and expose TCP 80 and 443 there. Add a Proxy Host using the domain, forwarding scheme `http`, the Noise container name and port 8080. Request the domain certificate on the SSL tab and enable Force SSL. Keep the upstream HTTP port private. [Nginx Proxy Manager guide](https://nginxproxymanager.com/guide/) · [Shared Docker network setup](https://nginxproxymanager.com/advanced-config/#best-practice-use-a-docker-network)
* **Caddy.** Enable the same HTTP listener and public origin. In the Caddyfile site block for the domain, set `reverse_proxy noise:8080` when the containers share a network, or `reverse_proxy 127.0.0.1:8080` when both services run on the same host and Noise listens there. Caddy handles domain certificate issuance and renewal. [Reverse proxy settings](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy#defaults) · [Automatic HTTPS](https://caddyserver.com/docs/automatic-https)

Test the HTTPS control request and the native UDP invite separately from outside the LAN. A reverse-proxied request uses the configured public origin. Forwarded host headers confer no authority. Operator commands require the separate loopback operator socket and its file-derived credential.

### Enable browser voice and video

Enable HTTP on loopback or trusted HTTPS for browser signaling. Set `NOISE_RTC_ADDR` to the WebRTC UDP listener, for example `0.0.0.0:47991`. Set `NOISE_RTC_PUBLIC_ADDR` to the reachable **IP and UDP port** that friends will contact. Publish that UDP port on the container and forward it on a home router. A host with both local and remote clients needs a media address reachable from both. The gateway uses ICE-lite with one advertised host candidate. Voice and game audio use Opus. Video can use VP8 or AV1. All three listeners are independently configurable, with native QUIC as the only public listener by default.

Send a complete gathered SDP offer in `{"session":"…","request":{"area":"rtc","command":{"channel":2,"sdp":"…","tracks":[{"mid":"0","direction":"publish","kind":"audio","track":1},{"mid":"1","direction":"watch","kind":"video","track":21,"codec":"av1"}]}}}`. Each mapping corresponds to one send-only or receive-only transceiver. The result contains the SDP answer. Query `presence` for existing track IDs and codecs before watching. If a requested track uses an incompatible codec, show the `unsupported_codec` reason and keep the existing publication running. Every browser publication and subscription uses the same member and channel authorization as a native client. Close the peer connection to leave the call.

Use a separate receive-only peer connection for an additional Watch request while a member is in voice. The caller can dispose of a rejected Watch offer and keep the established call. The private-host regression `./scripts/test-browser-media.ps1 -CodecFallback` checks decoded voice, chat receipts and continued delivery to the existing viewers after a codec mismatch.

For browser publishers, the optional signaling field `video_target_kbps` sets a desired rate per published video track. The gateway queries the shared allocation every 500 ms when the sender requests a target or the host has a configured budget. Browsers that negotiate `goog-remb` receive a session-wide bitrate ceiling, including an audio allowance. The browser controls how it distributes that ceiling across its tracks. Without either setting, the browser uses its own congestion control. When the host has a budget, `presence` includes `allocation.requested_kbps` and `allocation.effective_kbps` on the publisher's own registered video tracks. A client can use these fields for its **Limited by server upload** indicator or apply the effective per-track maximum to its sender.

On Windows, build `noise-server` and `noise-codec-probe` with Cargo, then run `./scripts/test-browser-media.ps1 -Browser both -NativeAv1`. The test uses local Chrome and Edge, a synthetic microphone, moving video and a private test host. The optional AV1 leg also requires FFmpeg and FFprobe on PATH.

### Offer viewers a smaller stream

The default container forwards compressed media. It includes the stripped Rust server and its runtime libraries. The optional GPU image adds FFmpeg. On this Linux/amd64 build, Docker Desktop listed the images at approximately 27 MB and 769 MB respectively. Build the GPU image on a Docker host with NVIDIA GPU access and use a volume initialized and bootstrapped as described above.

```powershell
docker build --target gpu -t noise-server:gpu .
docker run --rm --gpus all --mount source=noise-dev-state,target=/data -p 47990:47990/udp noise-server:gpu
```

The GPU image enables `/usr/bin/ffmpeg`. On Windows, set `NOISE_RENDITION_FFMPEG` to the absolute path of an FFmpeg build with AV1 NVENC before starting the host. During startup, an enabled host runs one small AV1 rendition in the background to check the decoder, scaler and encoder together. If a CUDA stage is unavailable, it tries software scaling and then software decoding. The GPU encoder is required. A request arriving during the check waits for that same result. If detection fails, the next request after 30 seconds can retry. Real streams consume encoder sessions on demand. Restart the host after changing drivers or the FFmpeg installation.

The source announces its codec and format with its native publication. For a 640×360, 30 fps, SDR AV1 track 21, the following request asks for a 320×180, 15 fps version at 600 kbps. Authenticate with the viewer's session as for other product requests.

```json
{"area":"rendition","command":{"channel":2,"source":21,"height":180,"fps":15,"kbps":600}}
```

Poll the same request until `status` is `ready`, then subscribe to the returned `track` using native media or an AV1 browser transceiver. Identical requests share a worker. The original track stays available at its original dimensions. The host starts up to two workers, stops a rendition after 15 seconds without a viewer, and releases it when the source leaves. A forwarding host reports `renditions_disabled`. The conversion currently accepts explicitly identified 8-bit SDR AV1 and validates the bitstream and output dimensions. HDR tone mapping and cross-codec conversion remain open.

For a resize on the same native AV1 share, await `Av1Publisher::update_format` before sending the first keyframe at the new size. The original publisher session can change its width and height while retaining its frame rate, color, track ID and active viewers. A supported lower rendition keeps its publication and viewers, adapts its width to the new aspect ratio, and resumes on a verified keyframe. Existing viewers continue on the same RTP timeline. If the source becomes smaller than the requested height or the derived width falls below 128 pixels, the host closes that rendition and leaves the original available.

Each derived track registers its requested bitrate with the same upload allocator as a native publication. When the grant changes, the worker can start a replacement encoder on a source keyframe and switch once the replacement has decodable output. This briefly uses a second encode session. The host limits each encoder's compressed input queue to 64 MiB, and the steady-state queue to eight frames. An encoder change is spaced at least five seconds from the previous one. A positive grant below 50 kbps requests the encoder's 50 kbps floor. These settings affect the smaller stream. They leave the original publication running.

Run the end-to-end container check with `./scripts/test-browser-media.ps1 -Browser chrome -ContainerImage noise-server:gpu -GpuRendition`. It creates and removes its own test volume, publishes a native AV1 source, and checks simultaneous browser decode at both sizes. Its HTTPS test origin proxies to a loopback web control port. Media uses the selected host interface and a separate UDP port.

The rendition keeps source keyframes when reducing the frame rate. It also produces periodic keyframes about every 125 ms for viewers joining a source that ignores keyframe requests. Its one-frame rate-control buffer limits bursts. Individual encoded frames can exceed the nominal buffer size.

## Background transfers during calls

SQLite operations and password hashing run on bounded blocking workers. While media is active, the host paces history backfill and attachment chunks across callers. The initial aggregate ceiling is 1,000 kbps, adjustable with `NOISE_BACKGROUND_KBPS`. Allow for this when setting the video payload budget. The server checks channel access after a pacing wait. A transaction updates the payload totals with each write. Checking the remaining quota has constant cost as retained history grows.

Native upload, download and history-sync streams use Quinn priority −3 in both directions. Video pictures use −1 or −2, control defaults to 0, and Quinn schedules voice datagrams before stream frames. This applies before encryption on UDP and on the TCP carrier. Each TCP connection preserves its ordered encrypted byte stream, so other connections rely on application pacing. Browser background requests also set Fetch priority to low.

During a call, download replies and cooperating uploaders use up to 8 KiB of raw file data per round trip. Each upload acknowledgement carries the next chunk limit so a sender can adapt to a call starting or ending mid-file. The hard protocol limit stays at 64 KiB for older senders. History pages contain up to eight messages during a call, subject to the existing response byte limit. If a bulk request waits more than two seconds for its pacing slot, the host returns `server_busy` and the client can retry from its confirmed position.

Use `noise-probe media <member-file> <voice-channel> 25 60` in a private test channel. Append `<text-channel> <attachment-id>` to repeatedly read a known file during playback. The probe reports frame and voice-marker deadlines, downloaded bytes and completed downloads. It uses tracks 1, 2 and 3 for the duration of the run.

To publish a synthetic live AV1 stream in a signed-in voice channel, build the Windows probe with `cargo build --locked --release --features native-nvidia --bin noise-codec-probe`. The example generates 30 seconds of 640×360 SDR video at 30 fps and requests 1,500 kbps. A compatible browser can watch it through the enabled WebRTC gateway.

```powershell
./target/release/noise-codec-probe.exe share-live ./noise-state/me.json 2 21 640 360 30 1500 30
```

The publisher pauses encoding at zero allocation, resumes with a fresh keyframe, and applies positive rate changes to its running NVENC session. The host returns the current allocation with a keyframe request and answers periodic rate queries as viewers leave. Older hosts use a separate rate query when a viewer joins. Each `live_encoder_kbps` line records the rate the hardware accepted. The `requested_kbps` field keeps the player's original target.

For a signed-in native playback check, start two synthetic publishers on separate tracks in the same voice channel. Run `noise-codec-probe watch-live <viewer-member-file> 2 21,22 6` on an AV1 NVDEC-capable Windows viewer. Each decoded pixel ID must match the track and RTP time. The report includes time from requesting Watch to the first picture, the longest interval between pictures including startup and the end of the sample, and decoder queue to pixel readback.

`./scripts/test-native-playback.ps1` creates a disposable local container, joins separate publisher and viewer accounts, and runs this test with two 3840×2160/120 sources. It shares Windows performance-counter anchors through a private temporary directory so each decoded ID can also be scored against its source's scheduled time. Every source tick due from Watch until 75 ms before the end counts. Missing frames count as misses, and the reported deadline includes clock uncertainty. Sign-out must release both tracks. The harness uses the published TCP port on loopback and the local NVIDIA GPU.

Add `-ShapeLink -Mbps 100 -Seconds 60 -AssertDeadlines` to test two 100 Mbps sources with a 250 Mbps shared cap in each direction and 10 ms delay on each container leg. The command fails if either track misses the 95% deadline or shows a gap above 250 ms. Its JSON includes traffic-shaper counters, connection and subscription times, GPU readiness, missing and late frames, and the time from Watch to the first verified picture.
