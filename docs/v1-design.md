# Noise v1 design

**Implementation status.** The Windows executable and Linux container serve membership, permissions, persistent chat and attachments, pinned native media, and opt-in WebRTC. The browser client connects guest invites, accounts, chat, attachments, voice, screen sharing and dual-stream viewing to the host. Since v1.4 the Windows app shows the host's web client in WebView2 and adds global keys, native GPU capture and a thumbnail source picker; the command-line client connects invites, accounts and chat over the pinned native transport. Native and browser device stores support offline reading, queued sends and recovery. The Windows backend also supports selected-window capture, hardware AV1, process-scoped stereo audio, separate microphones and dual-stream playback. The requirements below are the launch criteria. Client integration and physical video and acoustic latency qualification are in progress. [Runnable host](../README.md) · [Native client](native-client.md) · [Backend guide](backend.md) · [Transport measurements](relay-performance.md)

Four friends join a self-hosted server, talk while they play, share screenshots in chat, and watch a friend's game closely enough to react together. Two players can share their perspectives at the same time. Voice, desktop capture, game audio, and low-latency playback are the core of v1. The [first benchmark](media-benchmark.md) tests two simultaneous native SDR streams before substantial UI work. Launch qualification also includes concurrent HDR and SDR viewers.

## Client experience

The shared workspace follows the Neon studio design. A slim server rail and compact channel list leave the center for the conversation. The voice room uses a grid of participant and stream tiles. Opening a stream gives playback the main stage and moves participants into a strip. The joined channel sits above the microphone controls and stays available from text chat. The online roster occupies a compact right column.

The workspace places channels on the left, the selected conversation or voice room in the middle, and online members grouped by role on the right. The original [interactive prototype](mockups/client.html) records the earlier layout, including resizable or equal-width panes, System, Dark, Light and Nord appearances, and a corner scale informed by T3 Code 0.1.13. Its sample conversations and media controls run locally. [Earlier Windows and web sketches](mockups/index.html)

- **Joining.** A new visitor opens a valid invite, picks a display name, and enters chat. A browser remembers the guest on that browser. A guest can turn their identity into an optional account on that server and sign in from Windows or another device with the same membership and permissions.
- **Navigating.** Click a voice channel to join its room and see participant avatars. Choose a shared stream to watch it in the room. Opening a text channel keeps the call connected. The joined channel name above the mic controls returns to the room.
- **Speaking.** First voice join includes a mic check, device selection, and open-mic or push-to-talk setup. The default join action opens a live mic after device permission. Present the speaker choice as **Speakers (enables echo cancellation)**. Selecting it turns echo cancellation on. Show the active toggle in the mic check and beside Mute so the speaker can turn it off. With a headset, use the signal the device supplies and leave Noise's mic processing off. Noise suppression and boost stay off by default for either output. Keep gain and transmit mode accessible beside Mute.
- **Watching.** Show two live streams side by side and let the viewer choose which game's audio to hear. Keep the voice conversation audible. Request up to 4K/120 for **each** visible stream when bandwidth and hardware allow, including in small tiles.
- **Platform support.** Native Windows is the reference client for game capture, stereo audio, and the launch latency guarantees. The web client supports text, voice, and viewing, and offers sharing when the browser supports it. Browser viewers get the best mode they can sustain, up to 4K/120.

## Client controls

- Both clients bundle Figtree. Theme previews use the palette's sidebar, conversation surface, message text, and accent. Selecting a card applies it immediately on this device. The System card shows both operating-system appearances. Saved custom themes appear alongside the built-ins.
- The channel editor shows the icon users will see, with **Choose image…** and **Use default** beside it. New channels remain drafts until **Create channel**. Choosing an existing channel's icon or section updates that channel. An unsuccessful edit must report the error and restore the host's current value.
- Voice controls group microphone, output, transmit mode, gain, echo cancellation, and a local level test. Testing requires an explicit action. Closing the control stops its test. A moving level and a text status distinguish a working input, silence, and device failure.
- In **Settings → Voice & sharing**, Microphone includes the voice join preference. Playback adjusts voice and game audio independently during a call. Screen sharing saves the frame rate, bitrate limit and source audio preference for the next share. The share picker still asks which source to capture.
- Focus and selection stay visible without motion. Hover and panel transitions finish quickly and respect the platform's reduced-motion preference. Typing, audio toggles, and the meter respond immediately.

## Capture, audio, and delivery

**Watch stream** starts playback. Microphone transmission requires a separate, deliberate voice-join action. When the browser returns a screen-share video track without an audio track, show the sharer which audio source is actually active.

| User action | Audio sent with the stream |
| --- | --- |
| Share a game or application on Windows | Only audio from the selected game or application, preserving stereo game audio |
| Share a screen on Windows | System playback with Noise's own call and stream playback excluded, preventing listeners from hearing themselves |
| Speak while sharing | A separate microphone track, so choosing or muting game audio preserves voice |

In **Auto**, protect voice, smooth motion, and proximity to live play as upload falls. Reduce picture detail first. In **Manual**, target the player's chosen bitrate and warn when the sender's own upload cannot sustain it. The release criteria cover delivered resolution, frame rate, and latency. Players judge the resulting picture quality.

Manual mode has a server-capacity override. If admitting another viewer would exhaust the server's upload and no lower rendition is available, automatically lower the sender's effective target to a rate the server can forward to all subscribed viewers. Allow for voice, other active traffic, and transport overhead. Keep the player's selected Manual value and show it alongside the effective target with the reason **Limited by server upload**. When capacity recovers, return toward the selected target while keeping current subscriptions playable.

When **server upload** is the bottleneck in Auto, reserve capacity for voice and share the remaining video capacity fairly among active viewers. Count each viewer once across their subscriptions. A viewer watching two games shares their allocation across those tiles. Redistribute capacity a viewer cannot use. Lower picture detail as needed to keep everyone watching when a playable version fits, including the newest viewer.

Use existing hardware-accelerated codecs that meet the targets. Select a compatible codec for each delivery path and record the actual codec and settings in benchmarks. A specific measured shortfall would justify prototyping a custom codec. Codec selection remains open pending measurements.

When a Windows player shares an HDR game, preserve HDR on capable viewers' displays and show correctly tone-mapped video on SDR displays at the same time. A capable Windows viewer may decode the forwarded HDR stream and tone-map it locally. This qualifies at launch when the SDR output is correct and all four game-to-viewer paths simultaneously meet the latency and freeze limits. Joining on an SDR screen must leave existing HDR viewers in HDR.

If the browser cannot decode the active stream and neither the sender nor the server can supply a compatible version, keep the original stream running for existing viewers. Explain the reason in the browser's Watch panel and offer **Open in Noise for Windows** where applicable. The friend can continue using web voice and chat. Test this fallback with a single-encode sender and a forwarding-only server: clicking Watch must leave the active codec and existing subscriptions intact.

For a fast and a slow viewer watching the same game, aim to preserve the original stream for the fast viewer and deliver a smaller version to the other. Support GPU access in the server container so a capable host can generate lower-quality versions on demand. A server without a GPU can forward sender-provided versions. Evaluate both the dGPU and the iGPU for Windows encoding, including frame-copy cost. If player and server share a machine, count both workloads when measuring impact. The precise fallback when neither machine can sustain two qualities remains open.

## Server and network

Ship the same Rust server as a container for dedicated hosts and as a bundled executable launched by **Host server** in the Windows app. The Windows path works without a container runtime. When the host closes the client window while hosting, ask each time whether to keep the server running or end the session.

> **Status (v1.4 and later).** The WebView2 Windows app has no **Host server** screen. The installer still ships `noise-server.exe`, which runs a host from the command line without a container ([Operator commands](backend.md#operator-commands)); the recommended host is the Docker container.

| Setting | Default and behavior |
| --- | --- |
| Native access | Friends connect directly to the reachable server using a separate encrypted, non-HTTP protocol. The native invite carries its public-key fingerprint. Verify it before guest setup or sign-in and stop on mismatch. Persist the server identity across restarts. |
| HTTP and HTTPS | Both off by default for the Windows-hosted server and the container. With this setting off, expose **zero HTTP(S) endpoints**, including for native signaling, health, or administration. |
| Browser access | The host explicitly enables the web interface. For a public invite, favor the lowest-friction trusted HTTPS setup, including a reachable public IP without a domain. Also support self-signed certificates and clearly explain client trust warnings before the invite is copied. |
| Router setup | Guide the host through manual port forwarding and reachability checks. Show the ports and protocols for enabled features. The host makes the router changes. |
| Deployment guides | Provide direct setup instructions plus optional walkthroughs for Nginx Proxy Manager and other popular open-source reverse proxies. Direct hosting supports all core features without a reverse proxy or a Noise-operated cloud service. |

A trusted public-IP certificate with automatic renewal is a candidate for the guided web setup. A self-signed deployment needs a documented way for clients to establish trust. [Let's Encrypt IP certificates](https://letsencrypt.org/2026/01/15/6day-and-ip-general-availability) · [Browser microphone secure-context requirement](https://www.w3.org/TR/mediacapture-streams/#navigator-interface-extensions)

**Proposed operator workflow.** Give the container operator a local command to claim the owner identity, mint the first invite, and check server health with HTTP(S) disabled. Keep owner credentials out of routine logs. On Windows, choosing **Keep running** leaves a reachable tray control. Reopening the app reattaches to that server.

In the setup guide, test the invite and media connection from outside the LAN. A friend on another connection can perform this check without a Noise service. Show web, native, and media reachability separately. A working HTTPS page establishes only the web path. Document the individual forwarding rules once transports are selected. On startup after a long downtime, check certificate validity and report whether the web invite is ready. [Hosting and browser feasibility notes](research-notes.md)

If the external test fails, help the host distinguish a local forwarding or firewall issue from an upstream restriction. When the ISP uses carrier-grade NAT and the host has no reachable public IPv6 address, explain that the home router's forwarding rule stops at the ISP's NAT. Offer two v1 setup paths: have a friend with a reachable PC use **Host server**, or deploy the Noise container on a publicly reachable VPS. In both cases, show who will operate the server and where chat history will live.

## Membership, chat, and privacy

Any member with an account on the server can create an invite. Guests can participate and need an account to create invites. The creator chooses an expiry date and time. Links are reusable until expiry, with an optional maximum redemption count, including one.

Count a use when a new membership is successfully created. Commit membership and consumption of a use together so a retry is safe and two simultaneous joins cannot claim one remaining use. Opening or previewing a link leaves its count intact. A single-use invite limits admission via that link. Once the guest creates an account, the agreed member invite permission applies.

The server owner can appoint moderators. Both the owner and appointed moderators can revoke any invite and remove members. Revoking a link blocks future redemptions and preserves existing memberships. Removing a member ends their access across active sessions, including chat, voice, and streams.

For private text and voice channels, the owner creates roles, assigns members to them, and grants those roles access to individual channels. A member with any granted role can enter. The server enforces the grant for text history, inline images, file downloads, and live voice and stream subscriptions. When a member loses their last qualifying role, end their active subscriptions to that channel and deny subsequent requests for its content.

Moderators need a qualifying role to read a private channel's history or join its voice call and streams. Their authority to revoke invites and remove members applies across the server regardless of channel access.

At account creation, give the member a personal recovery code to save separately from their device. They can use it to set a new password on that server. If they also lose the code, the server owner can verify their identity outside Noise and issue a one-time reset for that account. Both paths restore the same membership and permissions. When a personal recovery code is redeemed, replace it with a fresh code for the member to save.

A successful reset through either recovery method revokes every previous session for that account on that server, including active connections and credentials used to renew sessions. Each device needs a fresh sign-in before it can fetch server content or send queued items. A disconnected device learns of the reset on reconnect. Until then, its existing offline limits apply, including the 24-hour private-channel window measured from its last successful permission check.

Store text history on the host's disk and preserve it across restarts. By default, messages and attachments have no age-based expiry. A host can explicitly configure a time-based retention period. Channel access grants access to all retained messages in that channel, including those sent before a member joined.

Warn the host as usage approaches the configured server storage limit. Preserve existing history when a new upload would exceed it. Reject the upload, tell the sender the server has insufficient space, and keep accepting text messages that fit. Enforce the limit across concurrent uploads and release space reserved by failed transfers. Publish a message with attachments only after its attachments have been accepted. The server limit is separate from the client's offline cache budget.

At launch, text channels accept images and general file attachments up to a host-configurable per-file size limit. Show the current limit when selecting files and enforce it on the server. A pasted or dropped image gets a preview before sending and appears inline in the conversation. Other files appear with their name, size, and a download action. Store attachments on the host and expire each with its message under the retention policy.

Encrypt microphone audio and game video in transit. Inform people joining that the self-hosted server can access the media, including decoding game video to serve lower-quality streams. Trust in the server operator is part of this design.

### Offline history and queued sends

By default, the client automatically syncs retained messages, inline images, and general file attachments from every channel the member can access. Download the content in the background up to the device's cache budget, including files the member has never opened. Show whether an attachment is available offline so a member can tell what finished syncing before the host disconnected.

The Windows client starts with **5 GB total** for downloaded history and attachments across all joined servers. Settings lets the user adjust that shared limit and see how much each server uses. Lowering the limit uses the same eviction policy as a full cache. Unsent work stays protected.

The web client defaults to **250 MB per server web address** for downloaded history and attachments. Users can adjust the limit in web settings. Background sync respects both the chosen limit and the storage the browser makes available. When either limit is reached, apply the cache eviction policy below.

The Windows app can start while the host is offline, reopen synced history, and queue a reply. In v1, the web client supports offline reading and composing only while the previously loaded Noise tab stays open. Closing or reloading that tab requires the host to be reachable before the web client can load again. The same private-channel access window applies on both platforms.

When space runs short, evict the oldest downloaded attachment payloads first. Preserve message text and filenames where possible, and mark evicted files as available to download again while online and authorized. Background sync should skip an evicted file while restoring it would displace a newer attachment. Protect unsent messages and queued uploads from cache eviction.

By default, private channel history stays readable offline for **24 hours from the last successful server permission check** for that identity and channel. At expiry, lock cached private messages and attachments, including an already-open view. Reopening the app or reading from the cache does not renew access. When the server confirms loss of access, immediately delete that channel's Noise-managed cached history and attachments for that identity, including previews. If access returns, sync fresh from the history the server still retains. A disconnected device learns of new revocations, deletions, and shortened retention only on reconnect.

When a host enables age-based deletion, each client removes a message and its cached attachments and previews at their last known server expiry, even while offline or while private-channel access is still valid. If the client was closed or asleep at expiry, remove expired content before displaying history again. On reconnect, apply retention changes received from the server and remove anything already expired under the updated policy.

The outbox keeps unsent content under the originating server, identity, and channel and shows it as pending until the server acknowledges it. On reconnect, verify the server identity, refresh permissions, and have the server reauthorize each send. A retry after a lost acknowledgment must produce only one visible message. A rejected send needs a visible failure state so the author knows it never reached the channel.

If the server confirms that an undelivered item lost its destination because the author lost channel access, mark it **Failed — channel access removed** and stop automatic retries permanently, including if access returns. Keep the author's own unsent text and attached file available in their outbox to copy, save, or discard. Purge cached channel material, including any quoted-message preview, under the revocation rule above. Opening the failed item does not reopen the channel.

Measure a queued item's age from when the author clicks **Send**. Once access is confirmed, automatically submit undelivered items less than one hour old. At one hour or later, hold the item for the author to review and explicitly send or discard. Restarting the client or retrying a connection preserves the original queue time. For a send whose acknowledgment was lost, check its delivery receipt first so an already-posted message never appears as awaiting review.

Bind local history and pending sends to a stable server identity and an account or guest ID. A timeout leaves the outbox pending. A changed native server fingerprint stops synchronization before any pending text or attachment is disclosed. Preserve the original device data in both cases. Only an authenticated response can confirm removal from a server or channel. The offline access policy determines when local reading is permitted.

When a member chooses **Sign out** of one server, pause outgoing sends for that account during the sign-out flow. Show any unsent items and let the member copy their text or save their attachments. On confirmation, end the local session and clear that account's Noise-managed cache and outbox for that server on this device. If the member cancels, keep the session and apply the usual outbox rules.

For reconnect tests, interrupt a send after the server commits it but before the client sees the acknowledgment. Retry with the same client-generated ID and recover the original delivery receipt. Also test a pending image when the local history cache is full. Eviction of downloaded content must preserve pending work. On catch-up, apply server deletions and retention changes. If the server can no longer replay changes since the client's last sync, rebuild the authorized history from a fresh snapshot.

When showing cached history, display the last successful sync and the pending state of outgoing messages. Clear stale voice presence and Watch controls on disconnect. If queued attachments are supported, retain their bytes before reporting them queued so moving the original file cannot silently change a pending send. Use the native encrypted connection for Windows sync when HTTP(S) is off. Schedule background backfill and attachment transfers below live voice and video.

When a device learns that password recovery revoked its session, lock that account's outbox on the device. Only a fresh sign-in by the same account on the same server unlocks it. Resolve any outstanding delivery receipts, then hold every still-undelivered item for explicit review regardless of age. The author can discard it or confirm sending if channel access still permits it. This recovery rule overrides the usual one-hour auto-send rule.

## Launch performance requirements

Qualify dual 4K/120 at 25, 50, and 100 Mbps per stream on explicitly capped links. Publish each profile's outcome before choosing an advertised bandwidth minimum. Include the server upload required for the tested number of subscribers.

The targets apply on supported Windows hardware with enough bandwidth, negligible packet loss, and **20 ms total one-way network delay from sender through server to viewer**. Define supported configurations from measured results. Publish hardware, drivers, bitrate, codec, network conditions, and display mode with each result.

| Workload | Requirement |
| --- | --- |
| One 3840 × 2160 stream at 120 fps | At least 95% of frames reach the viewer's display within 75 ms of appearing on the player's display. |
| Two 3840 × 2160 streams at 120 fps, viewed side by side with voice active | Each stream must independently meet the same 75 ms requirement. A gap longer than 250 ms without a new visible frame on either stream fails the repeat. |
| Two HDR games, with one HDR Windows viewer and one SDR Windows viewer each watching both at 4K/120 | All four game-to-viewer paths must qualify simultaneously with voice active. On each path, at least 95% of frames must appear within 75 ms and the longest visible freeze must be at most 250 ms. |
| Variable-refresh game below 120 fps in 120 fps streaming mode | Send a fixed 120 fps stream, repeating the most recent source frame when necessary. Score the 75 ms deadline against distinct frames shown by the source. A repeated frame gives no latency credit and cannot end a visible freeze. |
| Windows voice with both streams active, wired headsets, and default mic processing | At least 95% of measured callouts reach the listener's headphones within 75 ms of the sound reaching the speaker's mic. |
| Impact on a player's game | Measure and publish the change in 99th-percentile game frame time before selecting a numerical launch threshold. The first synthetic video benchmark measures the media pipeline. A later game workload is needed to quantify gameplay overhead. |

## Extensibility and first milestone

Keep capture, codec and adapter selection, media transport, storage, and client presentation sufficiently separate and documented for a contributor to replace a backend or add a client feature by rebuilding Noise. A public plugin API is deferred. Specific Rust crates, wire protocols, storage engines, and the open-source license remain implementation or project decisions.

The first milestone uses two Windows senders, a container server, a Windows viewer, and synthetic moving content. Use this machine as the test bench. Start with separate processes and use VMs where they improve isolation and their media capabilities can be verified. The [benchmark specification](media-benchmark.md) defines what a local result proves and what still requires a physical measurement.
