# Mac capture engine

`CaptureEngine` picks, captures and encodes one share. The coordinator owns the review window, audience, menus, wording and publishing. Implements W168–W173, W186–W191, W193, W203 and W239. macOS 14+, Swift 5 mode, internal to the `Noise` target.

Link `ScreenCaptureKit`, `VideoToolbox`, `CoreMedia`, `CoreVideo`, `CoreGraphics` and `AppKit`. All are auto-linked by `import`.

## Setup

```swift
let engine = CaptureEngine(
    configuration: CaptureEngineConfiguration(
        // true ONLY if room audio is rendered inside this process.
        // A helper process or WKWebView does not qualify. Default false,
        // which withholds All Mac audio (W186).
        noisePlaybackIsInProcess: false,
        excludedBundleIDs: []),            // Noise's own ID is always added
    onVideo: { (packet: CaptureVideoPacket) in },   // encoder thread
    onAudio: { (packet: CaptureAudioPacket) in })   // audio capture queue
engine.onEvent = { (event: CaptureEvent) in }       // main actor, in order
```

Create and call the engine on the main actor. These are safe from any thread: `haltOutput(_:)`, `requestKeyframe()`, `setBitrate(kbps:)`, `stats`.

## Calls

| Call | Effect |
| --- | --- |
| `chooseSource() throws` | Opens the macOS picker at once. If a share is live it pauses first (W187). |
| `cancelPicker()` | Abandons an open picker. |
| `previewImage(for: source, maxPixels:) async throws -> CGImage` | One local still for the review window. Never send it. |
| `requireVisible(sourceID) async throws` | Check that the selected source is still available before starting the helper. |
| `goLive(sourceID, audio:, settings:) async throws` | Rechecks and starts the selected source. Returns once video capture runs. Audio failure does not throw (W188). |
| `discardPendingSource()` | Drops a reviewed source. An original share stays paused. |
| `pause()` | Pauses picture and stream audio. |
| `resume() async throws` | Resumes the same source after checking it again. |
| `stop()` | Ends the share. |
| `setAudioMuted(_:)` | Deliberate mute. Survives pause, resume and source changes. Reset by `stop()` or an ended share. |
| `changeAudio(_:) async throws` | Off, window app, one app or all Mac audio. Throws and leaves audio off on failure. |
| `chooseAudioApp() throws` | Opens the picker in app mode. macOS 15.2+. |
| `listAudioApps() async throws -> [CaptureAudioApp]` | Fallback list. Needs screen recording access and never prompts for it. |
| `dismissAudioOffer()` | Retires the W190 offer. |
| `stopFailedAudio()` | Main actor, synchronous. Cuts stream audio and keeps the picture when the publisher fails. Sets the choice to Off and clears the W190 offer without an event. A `changeAudio` in progress throws `.superseded`. Mute is unchanged. |
| `update(settings:) async throws` | Changes size, frame rate, bitrate or cursor while live. |
| `requestKeyframe()` | Next picture is independent. A still source re-encodes its current picture. |
| `haltOutput(_ reason:)` | Closes the output gate on the calling thread, then pauses. |
| `CaptureEngine.hasScreenRecordingAccess` | Silent check for W189. The picker itself does not need this access. |
| `allMacAudioAvailable` | Whether to offer All Mac audio. |

## Events

| Event | Meaning |
| --- | --- |
| `.sourceSelected(CaptureSource)` | With `shareOnPick:true`, proceed directly to `goLive` with the picked ID. Otherwise await native review. |
| `.pendingSourceLost(UUID)` | Invalidate that choice and any review. Fail an initial start or keep the old share paused. |
| `.pickerCancelled(CapturePickerPurpose)` | `.source` or `.audioApp`. A paused original stays paused. |
| `.pickerFailed(purpose, CaptureFailure)` | The picker could not open, or the choice could not be verified. |
| `.audioAppSelected(CaptureAudioApp)` | Pass it to `goLive` or `changeAudio(.app(app))`. |
| `.live(CaptureSource)` | Capture runs. Sent after start, resume and switch. |
| `.paused(CapturePauseReason)` | Show W171 now. No media follows until `.live`. |
| `.resumeAvailability(Bool)` | Show or hide Resume (W172, W193). |
| `.ended(CaptureEndReason)` | The share is over. Never restarts or picks another source. |
| `.audioActive(CaptureActiveAudio)` | What audio is captured now, including `.off`. Clear the video-only notice when the requested sound is active. |
| `.audioUnavailable(CaptureAudioFailure)` | Show Sharing video only (W188) or the app-quit notice (W190). |
| `.audioAppAvailable(CaptureAudioApp)` | The same app runs again. Offer Share [app] audio. Nothing starts by itself. |
| `.audioOfferRetired` | Remove that offer. |
| `.encoderChanged(CaptureEncoderInfo)` | Actual encoder, at start and on every change (W191). |

## Media

`CaptureVideoPacket` carries one Annex B access unit with four-byte start codes in `data`. The publication fixes `CaptureSettings.codec` before capture. H.264 key frames begin with SPS and PPS. HEVC Main key frames include VPS, SPS, PPS and IDR. Both disable frame reordering. The packet also carries `isKeyframe`, `width`, `height`, `timestampMicroseconds` (host clock, strictly increasing within one engine) and `generation`.

ScreenCaptureKit hands off each picture to a single pending slot on the encoder. A newer picture can replace one waiting for VideoToolbox. Closing the generation still fences all media delivery. HEVC requires a hardware encoder. If the startup probe fails, start the publisher in H.264. A failure during a live HEVC publication must never put H.264 bytes on the same track.

The HEVC probe checks three blank frames before publishing. The encoder reuses the successful mode for matching dimensions and frame rate. Above the pixel rate of 1440p60 it tries ordinary real-time hardware first. At lower rates it tries dedicated low-latency hardware first. If creation fails it tries the other mode. A missing initial frame after 1.5 seconds, a missing forced IDR or an encoder error also triggers a retry with the alternate mode first. Four consecutive failures end the share. A new share then uses H.264 for the rest of the app session.

- `generation` changes on every start, resume and switch. The first packet of a generation is a key frame.
- Dimensions can change within a generation after a resize. That packet is a key frame. Call the host's format update before sending it.
- No periodic key frames. Forward viewer requests to `requestKeyframe()`.
- A still source produces no packets.

`CaptureAudioPacket`: `data` is interleaved little-endian Float32, 48 kHz stereo, `frameCount` frames, on the same clock.

## Callback rules

- `pause()`, `stop()`, `haltOutput(_:)` and a detected lock close a gate that covers both callbacks. After one returns, no further packet is delivered. A callback already running finishes first.
- Never block in a media callback and never call `DispatchQueue.main.sync` from one. Copy to a queue and return. Calling `haltOutput` from a callback is allowed.
- The helper may still hold bytes received before the pause. Drop that queue on `.paused` and `.ended`.

## Following a game (W203)

With existing Screen Recording access, sharing a recognised launcher can follow its game. Only League can also start in a match and return to a separate client. The live watcher uses window IDs, process identity and ancestry. Hidden windows count as pre-existing. A tie between processes, an unverified Java runtime or a Wine wrapper cannot win. Only a selected target causes a ScreenCaptureKit lookup. No bridge request starts a switch.

The engine prepares picture and optional app audio with one window filter behind a closed gate. A fresh scan must confirm the same window and process before commit. The coordinator vetoes changes during user review and flushes the helper on the existing publication. The old audio worker is retired, and new PCM waits for a confirmed keyframe on the same publication. A failed picture or identity check keeps the current source and waits three seconds before retrying that target. Failed game sound leaves the verified picture running with audio off. No launcher sound carries over.

The new window replaces the live pick, monitor and local title together. Resume checks that pick. A missing game window can be replaced inside the same process. Return waits two seconds after exit. Unknown process state counts as alive for up to 30 seconds. A confirmed window closure has a separate hard limit of three seconds for handover, including capture startup.

## Behaviour to know

- Nothing leaves the engine before `goLive`. Nothing resumes except through `resume()`, `goLive` or `changeAudio`.
- Closing the current window ends the share, including during review, subject to the live handover limit above.
- With access, a minimised known game holds only picture until restored. Hiding the app still pauses. When another window leaves the screen, output is held at once. If a Space change explains it, the share continues after about half a second. Otherwise `.paused(.windowHidden)` follows. macOS does not say publicly whether a window was minimised, so an app that hides its window instead of closing it also pauses.
- Presenter Overlay would add the camera, so it pauses the share with `.presenterOverlay`. Resume becomes available when macOS reports that it is off, and never starts by itself. Until then one local stream stays open to hear that report. Its pictures are discarded, and lock, sleep, a source change or stop closes it.
- If that stream closes early, Resume can be offered while the overlay is still on. The next start then waits 0.75 seconds before sending anything. `resume()` and `goLive` throw `.presenterOverlay` if the overlay is on. Ask the user to turn it off and try again.
- On macOS 14.0–15.1 the picker does not say which window was chosen. The engine matches its frame against the window list. If two windows match, the choice fails with `.sourceUnverified` and nothing is shared.
- App audio covers every window and tab of that app.
- When a relaunched app is offered, `changeAudio(.app(app))` needs screen recording access to find it again. Without access it throws `.audio(.screenRecordingAccessNeeded)`. Offer `chooseAudioApp()` instead.
- A window minimised or hidden during review cannot go live. `goLive` throws `.sourceNotRestored` and starts no picture or sound. Legacy review can retry after restoration. Direct mode discards the choice and requires a new pick. A window in another Space still works if it was seen on screen after it was picked. `goLive` can take about half a second to decide.
- Failures that happen while stream audio is muted send `.audioActive(.off)` without `.audioUnavailable`. If the app quits while muted, or its offer was retired by a mute, it is not offered again after unmuting.
- `listAudioApps()` and the audio picker refuse Noise, its helpers and WebKit's shared processes.

## Check on real Macs

The engine has not run on macOS yet. Check these on both macOS 14 and 15.2 or later, on M1 and a newer chip:

1. Lock with a moving and a still source. Record the viewer side and confirm that no lock screen picture arrives. Lock detection uses undocumented session keys.
2. Minimise a game and an ordinary window. Compare Command-H and switching Spaces. Follow a launcher into a match and back, checking viewer audio, mute, title, source revision and Resume after lock.
3. Start a picker choice with screen recording access denied, then pause and resume it. The engine starts a new stream from the same choice.
4. Window audio includes that app only. One-app audio survives a busy display share, and quitting the app keeps the picture.
5. All Mac audio excludes Noise. Leave `noisePlaybackIsInProcess` false until a recording proves it.
6. The reported encoder is hardware, viewers decode the first packet after start, resume and resize, and a still window answers a key frame request.
7. Resize a window, move it between Retina and standard displays, and unplug the shared display.
8. Presenter Overlay pauses the share before the camera reaches viewers. macOS reports it through a callback, so a first frame may slip through when it is turned on while live or before a new share. Confirm that turning it off offers Resume, that nothing resumes by itself, and that 0.75 seconds is long enough for a new stream to report it.
