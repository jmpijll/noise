# `noise-mac-publish` Pipe Protocol

Native Rust publisher helper for the macOS Swift app. Accepts VideoToolbox H.264 or HEVC (H.265) Annex B access units and optional 48 kHz stereo Float32 LE PCM audio over stdin, and publishes them over Noise's pinned native QUIC video and game-audio paths.

Build with:

```sh
cargo build --features opus-audio --bin noise-mac-publish
```

## Process invocation & security

- **Arguments:** none, or a single `-`. Any other CLI argument is rejected.
- **No secrets on CLI or in logs:** `pin` and `session` travel only in the initial stdin JSON line and are never logged to stdout or stderr.
- **Environment:**
  - `NOISE_DESKTOP_HELPER_ORIGIN`: set to `local` when the active Noise server is on loopback, or `remote` for non-loopback hosts (enforces DNS target safety before connecting).
  - `NOISE_NATIVE_TRANSPORT`: optional `udp` (default) or `tcp` override.
- **Descriptor 2 on macOS** carries the read end of a dedicated revocation pipe. The helper duplicates it and redirects diagnostics to `/dev/null` before connecting. The app and helper ship together and require matching pipe versions.
- **EOF / parent exit:** closing stdin (including parent crash) immediately shuts down audio/video QUIC connections, emits `ended`, and exits.

## Stdin protocol

Stdin consists of **one bounded UTF-8 JSON line** terminated by `\n`, immediately followed by a stream of **binary framed packets**.

### 1. Startup JSON config line

- Must be a single UTF-8 JSON object terminated by `\n`, at most **8192 bytes**, delivered within **10 seconds**.
- Unknown fields are rejected.

```json
{
  "host": "room.example:47990",
  "pin": "<server-sha256-pin>",
  "session": "<member-session-token>",
  "channel": 1,
  "track": 1,
  "audioTrack": 2,
  "audioLane": true,
  "audioEnabled": false,
  "width": 1920,
  "height": 1080,
  "fps": 60,
  "requestedKbps": 6000,
  "manual": false,
  "codec": "h264",
  "transport": "udp",
  "paused": false
}
```

| Field | Type | Required | Default | Rules |
| --- | --- | --- | --- | --- |
| `host` | string | yes | — | Relay `host:port` (IPv6 bracketed). Alias `address` accepted. |
| `pin` | string | yes | — | Pinned server TLS certificate fingerprint. |
| `session` | string | yes | — | Authenticated Noise session token. |
| `channel` | int64 | yes | — | Voice channel ID (`> 0`). |
| `track` | uint8 | yes | — | Video track ID. |
| `audioTrack` | uint8 \| null | no | `null` | Game-audio track ID; must differ from `track`. |
| `audioLane` | bool | no | `false` | Reserve `audioTrack` on video join. Set `true` only when host advertises streaming v1; requires `audioTrack`. |
| `audioEnabled` | bool | no | `false` | Open game-audio Opus publisher immediately after video joins; requires `audioTrack`. |
| `width` | uint16 | yes | — | Initial coded width (`2..=3840`). |
| `height` | uint16 | yes | — | Initial coded height (`2..=2160`). |
| `fps` | uint16 | yes | — | Initial frame rate (`1..=120`). |
| `requestedKbps` | uint32 | no | `6000` | Desired video bitrate ceiling (`1..=1_000_000`). |
| `manual` | bool | no | `false` | `false` = Auto (host grant + uplink + viewer hints); `true` = Manual (host grant only). |
| `codec` | string | no | `"h264"` | `"h264"` (default) or `"h265"` (alias `"hevc"`). SDR only; AV1 encode is not supported. Codec is fixed for the lifetime of a publication. |
| `transport` | string | no | `"udp"` | `"udp"` or `"tcp"` (overridden by `NOISE_NATIVE_TRANSPORT`). |
| `paused` | bool | no | `false` | Start in paused state (viewers stay connected; no media sent until `RESUME`). |

### 2. Binary framed packets

Every packet after the config line's `\n` uses a 5-byte header:

```text
+----------+-----------------+----------------------+
| type: u8 | length: u32 BE  | payload: length bytes |
+----------+-----------------+----------------------+
```

| Type | Name | Length | Payload layout | Behavior |
| --- | --- | --- | --- | --- |
| `0x01` | `VIDEO_FRAME` | `14..=2_097_157` | `[source: u64 BE][flags: u8][rtp_time_90khz: u32 BE][annex_b_au: 1..=2_097_144 B]` | `flags` bit `0x01` = keyframe (bits `1..7` must be `0`). H.264 keyframes must carry Annex B start-code-prefixed SPS + PPS + IDR NALUs; HEVC (`h265`) keyframes must carry Annex B start-code-prefixed VPS + SPS + PPS + IDR NALUs (no frame reordering / B-frames). Helper assigns monotonic mod-256 sequence numbers and sends on per-frame QUIC uni-streams tagged with the publication's codec. Dropped immediately when paused or awaiting a keyframe after resume/format change. |
| `0x02` | `AUDIO_PCM` | `8..=384_008`, multiple of `8` | `[source: u64 BE]` followed by interleaved stereo 48 kHz `f32` LE (`[L0, R0, L1, R1, ...]`, nominal `[-1.0, 1.0]`) | Non-finite values are clamped to `0`. Reframed internally to 10 ms (`480` stereo frames) and Opus-encoded (160 kbps fullband stereo) into QUIC datagrams on `audioTrack`. Silently dropped when paused or audio is not `"bound"`. |
| `0x03` | `PAUSE` | `0` | — | Immediately stops sending video and audio, flushes queued frames and partial PCM, and keeps QUIC connections alive so viewers remain connected. Never re-sends a previous frame. (Parent updates server-side pause state separately.) |
| `0x04` | `RESUME` | `0` | — | Resumes forwarding, rebases audio RTP clock on wall time, drops deltas until a fresh keyframe arrives, and emits `keyframe` (`reason: "resume"`). |
| `0x05` | `VIDEO_FORMAT` | `6` | `[width: u16 BE][height: u16 BE][fps: u16 BE]` | Drains in-flight video sends, calls host `video_format` (keeping declared `fps` if host lacks `format_fps`), preserves a short contiguous staged keyframe+delta GOP if all frames remain fresh (otherwise discards it and emits `keyframe` with `reason: "format"`). If the host rejects the format update, emits fatal `error` (`scope: "format"`) and ends the share without sending frames at the unaccepted geometry. |
| `0x06` | `RATE_CONFIG` | `5` | `[requested_kbps: u32 BE][manual: u8 (0\|1)]` | Updates requested video bitrate and Auto/Manual mode live without rejoining. |
| `0x07` | `AUDIO_CONFIG` | `1` | `[enabled: u8 (0\|1)]` | Live toggle for game audio (`0` = close audio publisher; `1` = open/bind game audio on `audioTrack`). Audio failures never end video. |
| `0x08` | `STOP` | `0` | — | Graceful shutdown: closes audio and video connections, emits `ended` (`reason: "stop"`), exits `0`. |

Protocol errors (unknown packet type, invalid length, invalid header flags/fields) emit a fatal `error` + `ended` (`reason: "protocol"`) and exit non-zero.

### Source revocation

The local source generation starts at zero for each helper and is independent of the relay publication ID. On a pause (including lock or hide), automatic handover or stop, Swift closes capture delivery, clears its queues and advances the generation. It writes one byte (`0x01`) per advance to the separate nonblocking pipe. A write failure closes that pipe and stops publication. Resume uses the new generation. Rapid changes may coalesce stdin controls without losing revocations.

Swift rechecks each selected packet before writing its header. A packet already in progress finishes framing. The helper drains pending revocations before accepting media, on every poll of a video send, before submitting an Opus datagram and before counting a video confirmation. Only an exact generation match can pass. EOF on the revocation pipe blocks all media. Stop cancels outstanding sends. Bytes already accepted by QUIC cannot be recalled.

## Stdout JSONL protocol

One JSON object per line (`\n`), flushed immediately.

### `ready`

Emitted once video QUIC connection, `media` join, and initial `video_target` succeed (timeout 15 s). `codec` is always normalized to `"h264"` or `"h265"` (even when `"hevc"` was passed in startup config). If `audioEnabled` was `true`, audio binds concurrently so video is not delayed; `audioState` starts as `"binding"` and transitions via `status`.

```json
{"event":"ready","track":1,"generation":123456,"codec":"h264","width":1920,"height":1080,"fps":60,"requestedKbps":6000,"hostGrantKbps":6000,"effectiveKbps":6000,"fpsUpdates":true,"viewerFeedback":true,"audioState":"off","paused":false}
```

### `keyframe`

Request that VideoToolbox force an immediate IDR keyframe (with SPS + PPS for H.264, or VPS + SPS + PPS for HEVC).

```json
{"event":"keyframe","reason":"viewer"}
```

`reason` values: `"viewer"` (relay keyframe request), `"delivery_drop"` (frame expired or QUIC send failed, rate-limited), `"viewer_recovery"` (steep viewer bitrate drop), `"resume"`, `"format"`.

### `sourceKeyframe`

The helper emits `{"event":"sourceKeyframe","sourceGeneration":1}` when QUIC confirms a keyframe for that source, including a keyframe staged during a format change. Swift consumes this event privately. After a handover, only a confirmation for the current live source releases sound. The cumulative `keyframesSent` counter remains a statistic.

### `status`

Emitted every **1 second** and immediately on state changes (`reason`: `"periodic"`, `"rate"`, `"pause"`, `"resume"`, `"audio"`, `"format"`). Swift should apply `effectiveKbps` to VideoToolbox whenever it changes.

```json
{"event":"status","reason":"periodic","paused":false,"audioState":"bound","width":1920,"height":1080,"fps":60,"requestedKbps":6000,"hostGrantKbps":6000,"uplinkCeilingKbps":6000,"viewerCeilingKbps":null,"effectiveKbps":6000,"manual":false,"framesSent":60,"keyframesSent":1,"framesDropped":0,"audioPacketsSent":100,"audioDropped":0,"rttMs":12,"awaitingKeyframe":false}
```

- `audioState`: `"off"` | `"binding"` | `"bound"` | `"failed"`. When `"failed"`, an optional `"audioError"` string explains why (never contains secrets).
- `audioState` changing from `"bound"` to `"failed"` means the audio connection dropped unexpectedly while video stays alive.

### `error`

Emitted on non-fatal errors (`fatal: false`, e.g. audio bind failure) and immediately before `ended` on fatal errors (`fatal: true`).

```json
{"event":"error","scope":"audio","message":"...","fatal":false}
```

`scope` values: `"config"`, `"connect"`, `"video"`, `"audio"`, `"format"`, `"protocol"`, `"transport"`.

### `ended`

Always the final stdout event before process exit.

```json
{"event":"ended","reason":"stop","framesSent":1200,"keyframesSent":10,"framesDropped":2,"audioPacketsSent":2000,"audioDropped":0}
```

`reason` values: `"stop"`, `"eof"`, `"disconnected"`, `"protocol"`, `"error"`.

## Latency, backpressure & timeouts

- **Low-latency video:** each frame has a 75 ms send budget (startup / post-resume / post-format keyframes get up to +150 ms grace matching Noise's native publisher). In-flight QUIC video streams are capped at 16; stdin reader never blocks on QUIC congestion — excess video frames are dropped and trigger `keyframe` (`delivery_drop`).
- **Pause/resume safety:** `PAUSE` sets an atomic gate in the stdin reader immediately, drains queued video frames, clears partial PCM, and keeps `awaitingKeyframe = true` until a fresh keyframe arrives after `RESUME`. No prior frame is retained or re-sent.
- **Timeouts:** startup config read 10 s; video connect + join 15 s; audio bind 5 s (with transient `track_busy` retries); `VIDEO_FORMAT` update 5 s; shutdown drain 1 s.
- **Codec immutability & H.264 fallback:** the relay and viewers fix `codec` per publication `(channel, track, generation)` (`VIDEO_FORMAT` changes only geometry and fps). Do not switch codecs on an existing helper process; to fall back from HEVC to H.264 while sharing, send `STOP` (`0x08`), call `streaming.end_publication` on the old `(track, generation)` (or allocate a fresh `(track, audioTrack)` pair from `presence`), start a new `noise-mac-publish` process with `"codec": "h264"`, and commit `streaming.set_publication` for the new `generation`. Viewer decoder support can be checked before or during a share via `streaming.preview` (`decoder_states`).
