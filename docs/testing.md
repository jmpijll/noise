# Testing Noise

Start with a local host, PowerShell 7, Node 24 and Chrome or Edge. From the repository root on Windows, run

```powershell
cargo build --locked --release --bin noise-server
./scripts/test-rc-client.ps1 -Binary target/release/noise-server.exe -Suite Journeys
```

The runner uses disposable data, isolated browser profiles and generated media. It can exercise the client without capturing a real microphone or desktop. Omit `-Suite Journeys` for the full client suite. Rebuild the binary after changing embedded web assets.

For macOS, run the [native publisher, app build and device checks](../desktop/macos/README.md). The cross-platform checks `node scripts/browser/mac-call.mjs` and `node --test scripts/test-mac-share.mjs scripts/test-auth-persistence.mjs` simulate the bridge. Set `NOISE_TEST_SERVER_BINARY` to a matching server to include real sign-in and revocation. The streaming integration suite `cargo test --locked --test streaming` covers the HTTP requests for publication, pause and resume.

## What users should experience

| Journey | Evidence required |
| --- | --- |
| Sign in again on a phone or PC | Remember is optional. A new tab restores a remembered account without extending its deadline. Revocation locks the workspace. An unrelated invite preserves the original guest. |
| Lose connectivity while chatting | The recipient gets the queued message once. It is still there once after reopening the chat. The draft survives a trip into a call. |
| Catch up on DMs | Muted and unread states remain distinct while filtering the inbox and jumping to the next unread conversation. |
| Close Noise or lock the Mac in a call | Closing keeps the call and its mic state. Locking pauses a share. A viewer sees the paused state until explicit Resume or Stop. An interrupted call offers muted rejoin after wake. |
| Switch a shared Mac window | Audio and picture pause before selection. Cancelling leaves the old source paused. Closing it ends the share. Failed audio never switches to a wider source. |
| Watch two streams and return from chat | The viewer sees two distinct sources and both players advance again. Voice and game audio arrive together. |
| Switch audio sources mid-share | A receiver measures the voice and game tones. A failed handover recovers or reports missing audio. The old source stops and changing game volume leaves voice volume alone. |
| Use the installed web app | Touch scrolling, rotation, keyboard and safe-area changes preserve access to chat. Stopping a stream returns to chat. Reloading offline keeps private content locked until reconnect. |
| Move a caller or play several clips | The person rejoins with the intended mic state. Two listeners receive an eight-clip burst and Stop ends it without creating extra sessions. |

## Run and interpret checks

- `Journeys` runs the scenarios above first. `All` continues with the remaining checks, including controls, accessibility, desktop bridge, media quality and throughput. `Unit` retains the Node test files, some of which start a real browser. `Browser` runs the standalone scenarios. The two narrower suites together cover `All`.
- Independent Node files use at most two workers. Unclassified files run separately. Keep media, browser and host tests out of that batch unless measured in isolation and together. Run both motion preferences for the sharing sheet.
- The client runner prints elapsed seconds and writes a GitHub step summary with labels, outcomes and elapsed times. A failure stops the run. Re-run the failing scenario directly before attributing a failure to machine load.
- For the room journey alone, run `node scripts/test-web-rooms.mjs --binary target/release/noise-server.exe`. Its `[journey]` lines measure reconnect to delivery, Watch to two advancing pictures, and return from chat to three fresh frames on each player. These include browser automation and polling. Compare repeated runs on the same hardware, browser, profile and load. For capture-to-display latency use the [media benchmark](media-benchmark.md).
- Keep the concurrency scenarios, runtime tests and [upgrade rehearsal](playtest.md#rehearse-upgrade-backup-restore-and-rollback) alongside browser checks. Require actual audio packets with `--require-voice-rtp`. If Chromium excludes loopback, use `--rtc-ip auto` only on a trusted network. This exposes the temporary RTC UDP port on the chosen adapter.

### Device and sharing checks for 2.1

The browser suite runs the 72 design trials, the hosted Settings and recovery flows, and a two-client private microphone test. For a focused run after rebuilding the embedded client, use

```powershell
$env:NOISE_TEST_SERVER_BINARY = (Resolve-Path target/debug/noise-server.exe).Path
node --test scripts/test-device-profiles.mjs scripts/test-phone-voice.mjs
node scripts/browser/settings-profiles.mjs
node scripts/browser/join-devices.mjs
node scripts/browser/voice.mjs --only W126-output,E45-choose,B5-phone-mic-focus,R5-phone-banners --sizes 1440,390
node scripts/browser/audio-switch.mjs --browser=auto --check-game-stats
```

Use synthetic labels in reports. Keep actual hardware identifiers, device labels and local setup records private. The old automatic mic fallback must remain inactive even when a previous installation saved it. Verify that a missing saved mic stays selected as unavailable so a future join cannot silently substitute a different microphone.

## What CI runs

The Linux job runs all Cargo targets in two complementary passes. The large-frame `high_bitrate_` tests run one at a time so other tests cannot consume their real-time delivery budget. Frame and keyframe-request limits stay in force. The concurrency job separately repeats chat and media admission together three times. Each randomized channel-access test keeps the same 300 ordered edits on private databases, so independent seeds can run together.

The image check starts the actual scratch relay with a read-only root and no added capabilities. It checks native health, HTTP health, web client delivery and shutdown. To reproduce it locally with Docker and Bash, run

```sh
docker build --target test .
docker build --target relay -t noise-server:ci .
bash scripts/ci-relay-smoke.sh noise-server:ci
```

The Windows job builds the release binaries, tests the native bridge and runs the full client suite. Pull request updates cancel superseded runs. Only successful branch pushes can save Rust dependency caches. Tags bypass them, and publishing builds the relay from the tagged checkout.

## Release checks and field testing

Before promotion, verify tag CI, the release downloads, server image digest and the [upgrade and rollback rehearsal](playtest.md#rehearse-upgrade-backup-restore-and-rollback). For 2.0.0, the following field checks continue after launch. Track fixes in 2.0.x.

Record the commit, OS, browser or WebView version, device, steps and outcome. Keep invitations, tokens, private messages, addresses and identity backups out of reports. The separate public smoke workflow requires a dedicated test host and short-lived invite. Keep its credentials out of ordinary CI.

| Environment | Check that automation cannot establish |
| --- | --- |
| iPhone home-screen app | Start a call, change speaker and headset routes, lock the screen, return, then reopen the app. Check actual loudness, call recovery and the chosen sign-in lifetime. |
| Windows with a game running | Start sharing in a match, return to the launcher, change game audio and verify the remote picture and sound. Check a modded Minecraft launcher, game focus, tray invites and DMs. |
| Windows with a second viewer | Mute the launcher, follow into the game and confirm silence. Try the old action after the source changes again. Compare game-only capture with All PC audio using a harmless tone in another app. Voice and video should continue throughout. |
| Headsets and speakers | Unplug the active headset mid-call. Check for sound leakage to speakers, then restore headphones before the mic. Try Undo, two opted-in headsets and leaving the call with a stream still playing. Repeat on an OS-controlled route and record where audio actually plays. |
| Two people on separate networks | Verify bidirectional speech, a second stream and audio recovery after disruption. Test linked DMs on two consenting servers, including one unavailable server. |

Keep emulation results separate from device results. The [release requirements](playtest.md) still apply.
