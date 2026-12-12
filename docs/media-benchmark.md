# First media benchmark

**Transport, live encoding and decoded pixel timing are runnable.** The native probes send frames and synthetic voice markers through a container on capped links. The prerecorded AV1 control times decoder input and verifies the saved bitstream. On Windows, `-Av1Mode clocked -NativeDetail -LiveDecode` runs two full-resolution synthetic sources, stamps each picture with an ID, and observes the same IDs in live decoder output. The browser interoperability test checks the original and a smaller GPU rendition. The proposed `noise-bench` command below covers the remaining capture-to-display work. [Run the probes](relay-performance.md#run-the-relay-on-windows-with-docker) · [Browser and GPU test](backend.md#offer-viewers-a-smaller-stream) · [Measured results](relay-performance.md)

**Question.** Can two Windows senders each share a moving 3840 × 2160 image at 120 distinct frames per second through the same Linux container server, while one Windows viewer decodes and displays both streams side by side and a voice call stays active? Use generated scenes. No game installation, account, or public web endpoint is needed.

## Test bench and topology

### Signed-in decoder measurements

The Windows playback harness starts a private container and publishes two moving, numbered synthetic scenes from separate member processes. Run one trial at a time on an AV1-capable NVIDIA GPU. Set `-Mbps` to 25, 50, or 100 for each profile.

```powershell
./scripts/test-native-playback.ps1 -ShapeLink -Mbps 25 -Seconds 60 -VerifyOffline -OpusVoice -AssertDeadlines
./scripts/test-native-playback.ps1 -MixedHdr -ShapeLink -Mbps 25 -Seconds 60 -AssertDeadlines
```

The first command reports when each scheduled source frame entered the live decoder and when its checked ID appeared in GPU readback. Sender A and the viewer exchange 10 ms Opus packets with identifiable synthetic callouts during the video sample. After both streams finish, FFmpeg independently decodes their archived inputs at full resolution and compares frame counts, dimensions and 128-bit frame hashes. Both video timing scores use the same source ticks, allow a 75 ms drain at the end of the observation, and count missing ticks against the 95% requirement.

The mixed trial publishes two 10-bit limited-range BT.2020 PQ sources. Two viewer accounts each receive both originals. One reads full-resolution PQ surfaces, and the other tone-maps every pixel to BT.709 on the viewer GPU. Known patch luminances span 0.1 to 1,000 nits. Two-way Opus runs during the same interval and is scored against decoded PCM. The shared ingress cap is 2.5 times the per-stream target. Egress allows 2.5 times that target for one viewer and 5 times for two. The container applies 10 ms of delay in each direction. These measurements end at GPU readback and decoded PCM. The optical and acoustic tests below cover physical outputs.

The mixed report checks source-patch fidelity and viewer conversion separately. For frames with the same checked ID on both viewers, it recomputes expected SDR RGB in double precision from the first viewer's decoded PQ luma and chroma. It compares this value with the second viewer's actual RGB within one 8-bit code per channel. The source-patch check also measures whether originally neutral swatches stayed neutral through encoding and playback. Inspect both fields alongside the timing verdict.

The Watch clock starts after the publishers have initialized their encoders and scenes and, for a duplex trial, after voice tracks have joined. It includes video subscription, decoder initialization and the wait for the first decodable picture. Each publisher reports its own setup duration. Per-patch p95 chroma error and SDR channel spread use all ID-checked pictures on the corresponding viewer. The matched-frame RGB comparison reports its smaller common denominator separately.

The default HDR encoder balances flat areas and fine texture. The experimental P4 source-fidelity profile shifts more of the same bitrate to flat areas. On the desktop GeForce RTX 5090, three staged one-minute runs with two 3840x2160/120 HDR publications at 25 Mbps each passed strict color checks. The production acceptance run missed SDR neutrality on one highlight in one keyframe. Its timing checks and the fresh December control passed. Sampled textured Y/Cb/Cr PSNR fell by 0.10 to 0.51 dB. Set `NOISE_HDR_FLAT_BLOCKS=source-fidelity` for a native HDR publication, or call `Encoder::new_hdr_pq_with_profile(config, HdrBlockProfile::SourceFidelity)`. It requires a registered CUDA surface and P4. Conflicting explicit controls return an error. The publisher reports the active `hdr_block_profile`. [Per-bitrate timing and colour results](relay-performance.md#signed-in-dual-hdr-playback-on-windows)

To compare synthetic HDR source composition on Windows, set `$env:NOISE_HDR_SOURCE='cuda'` and `$env:NOISE_NVENC_INPUT='cuda_surface'` for the mixed run. The CUDA compositor writes the moving scene directly into a registered P010 encoder surface. Set `NOISE_HDR_SOURCE=cpu` to render the same pixels in host memory. The encoder accepts `NOISE_NVENC_PRESET` values `p1` through `p5`. A/B tests should fix the preset for both runs. Each publisher reports the selected path, preset, pitch, skipped ticks, rate-control adjustments, and p95 durations of surface preparation, NVENC submission, and bitstream wait. Compute actual media Mbps as eight times `encoded_bytes_with_headers` divided by `submission_span_us`. The container applies shaping to the aggregate of both sources.

### Capture real generated Windows windows

`capture-windows` creates two borderless D3D11 windows, renders a different numbered scene in each, and opens Windows Graphics Capture on their process-owned window handles. The source records each successful DXGI Present. The capture session reads a checked marker from the resulting GPU texture. Duplicate callbacks contribute zero new pictures. The JSON includes the capture device, source DXGI adapter, per-window display mode and active target signal.

```powershell
cargo build --locked --release --all-features --bin noise-codec-probe
./target/release/noise-codec-probe capture-windows 3840 2160 120 15 --assert-cadence
./scripts/test-native-playback.ps1 -WindowCapture -ShapeLink -OpusVoice -VerifyOffline -AssertDeadlines -Mbps 25 -Seconds 60 -CaptureTrace capture-25.zip
```

The second command measures capture on its own. The signed-in test takes the actual captured textures through BGRA-to-NV12 conversion, hardware AV1 encoding, the Linux container, and two live NVDEC decoders. It compares each source ID with the ID read from decoded pixels. `generated_window_stages` includes every successful source Present during Watch with 75 ms available for delivery. The schedule-based scores also count ticks at which the renderer missed its Present. `-CaptureTrace` keeps the clock anchors and per-frame timing ledgers from both publishers and the viewer. All timestamps come from the same Windows PC.

### Present both decoded streams and select game audio

```powershell
./scripts/test-native-playback.ps1 -WindowCapture -PresentTiles -GameAudio -ShapeLink -Resources -VerifyOffline -AssertDeadlines -Mbps 50 -Seconds 60 -CaptureTrace full-50.zip
```

The two member processes each own a generated capture window. The viewer decodes both AV1 streams at full coded resolution and renders them to two 1920×1080 tiles. It reads the frame ID back from each tile of the actual swap-chain backbuffer. `present_to_viewer_present_return` measures from the source's submission to the successful return of the viewer's DXGI Present call. The report counts overwritten pictures, stale tiles and occluded submissions. A source can advance while the other tile retains its previous picture.

The synthetic audio generator uses the publishers' authenticated sessions for separate stereo Opus streams. Distinct left/right identities identify both the source and the channel. The viewer selects A throughout the video sample and switches to B for one additional second. Both voice directions continue through the switch. Game and voice scores start at the first sample of each 10 ms input block and end when libopus returns the matched PCM. The A/V timing section compares each 100 ms audio anchor with the nearest source Present, subtracts their original input offset and reports how much later video was available at the viewer. It includes the number of matched anchors. Audio devices, playback buffering and physical output require separate measurements.

For a synthetic rendering control, run `capture-windows 3840 2160 120 30 --render-only --resources`, then repeat without `--render-only`, then run the signed-in trial. All three use the same generated scenes. CPU figures are average occupied cores during the observation interval. GPU figures are one-second device-wide samples from NVIDIA's driver. Background applications can contribute to those GPU samples. Source inter-Present p99 describes the spacing between submissions. The `present_p99_us` field inside `source_window` measures time spent inside a single Present call.

Add `-ObserveTiles` to capture the viewer's generated window independently. Each tile carries its own marker. The observer counts a source ID once, including when multiple successful DXGI submissions occur between captures. `present_to_viewer_wgc_readback` includes the capture and marker readback cost. Its 75 ms and 250 ms continuity gates use the same Watch interval and source IDs as the presentation measurements.

Immediate presentation is available with `-PaceBufferMs 0`. For a timing comparison, `-PairWindowMs 1` through `4` lets it briefly wait for the other active decoder before drawing the pair. The wait counts toward source-to-viewer latency. Compare both the number of submissions containing two fresh tiles and the number of distinct IDs that reach viewer capture within 75 ms.

With `-SourceGameAudio`, each video publisher also generates stereo Opus in its own process. The viewer signs in with its own session and selects the matching audio track. The resulting `source_game_audio_stages` follows each block from its source clock through encoding, send, arrival and decoded PCM. `-GameAudio` generates the stereo signals inside the test viewer using separate signed-in publishing connections. To reproduce scores from saved observations, run `python scripts/check-capture-trace.py <report.json> <trace.zip>`. Add `--explain` to count the first missing stage of each frame and see how soon the viewer submitted another picture for the same tile.

For the per-sender link test on Windows, run

```powershell
./scripts/test-native-playback.ps1 -WindowCapture -ObserveTiles -SourceGameAudio -PerMemberLink -Resources -PaceBufferMs 6 -Mbps 100 -Seconds 60 -AssertDeadlines -CaptureTrace dual100.zip > dual100.json
python scripts/check-capture-trace.py dual100.json dual100.zip
```

`-PerMemberLink` assigns each member a loopback TCP port routed to the same container listener. Each sender uplink has its own 1.25× video-rate ceiling. The container shares an upload ceiling across viewer traffic and the publishers' return traffic. Each viewer downlink can carry 1.25× the requested video rates. The JSON records class counters and the time between counter snapshots. Docker Desktop proxies the outer TCP connection. Traffic shaping applies on the container leg. For a single-source control, replace `-SourceGameAudio` with `-SingleSource -OpusVoice`. The right tile stays idle, and the viewer and server caps halve.

`-PaceBufferMs` configures a per-tile buffer using RTP timestamps and local decoder arrival times. The generated 120 fps tile harness defaults to 6 ms. Pass `-PaceBufferMs 0` for the immediate-presentation control. The buffer's waiting time and any discards count against the same source-to-viewer deadlines. The independent WGC observer checks pixels on the generated viewer window. Optical scanout requires a separate measurement.

`-VariableCadence` presents 70–110 distinct generated pictures per second while the publishers encode on a 120 Hz slot clock. Repeated pictures retain their captured source ID. The trace contains the mapping from transmitted slots to content IDs. The scorer checks the actual markers returned by NVDEC and DXGI against this mapping. For a deliberate source hold, add `-SourceHoldAtMs 6000 -SourceHoldMs 450`. Both raw gaps and gaps excluding time spent caught up on the held picture are reported. A separate `-ViewerStallMs 400` run pauses the first decoder two seconds after Watch. A working freeze detector fails that trial. All three modes use actual successful source Presents as the latency denominator. The report separately counts intended source pictures that the fixture failed to present.

The inspected host runs Windows 11 Pro build 26300 with an Intel Core i7-14700K, 128 GiB RAM, an NVIDIA GeForce RTX 5090, and Intel UHD Graphics 770. During the generated-window test, the windows were on the RTX 5090's AORUS FI32U. Windows reported an active target signal of 3840 × 2160 at 143.856 Hz. The earlier machine-wide WMI adapter query returned 60 Hz for both GPUs. Use the fixture's per-output query for the active mode. Physical scanout requires an independent observer.

| Role | Placement and workload |
| --- | --- |
| Source A and B | Two Windows processes, each rendering a distinct synthetic window with a moving pattern and visible frame ID. Each Noise sender captures its own window through the regular Windows share path and publishes one native 4K/120 stream. |
| Server | One instance of the Rust server in a Linux container. Forward both original encoded streams. Leave HTTP(S) and GPU transcoding off for this test. |
| Viewer | One native Windows process. Subscribe to both full-resolution streams, decode both, and draw two visible tiles side by side. Select game audio from A. Keep voice enabled independently. |
| Audio | Supply distinct stereo test sounds on the two application audio tracks and a recurring identifiable voice-like signal on a microphone input. Verify the selected game track and the voice track at the viewer. |
| Network | Apply 20 ms total one-way network delay on each sender-to-viewer media path, including voice, and the equivalent delay on the reverse path. Use sufficient bandwidth and negligible loss. |

Start on the host with distinct client processes and identities. This exercises the container boundary and a shared GPU. Use Windows VMs only if they can expose the intended adapter, accelerate the chosen codec, and provide the required capture cadence. Identify every shared physical resource in the report.

### Inventory on Windows

Run from PowerShell and save the output with the result. Record the active source and viewer display modes again **during** capture and playback. A GPU model alone doesn't establish the active refresh rate.

```powershell
Get-CimInstance Win32_Processor | Format-List Name, NumberOfCores
Get-CimInstance Win32_ComputerSystem | Format-List TotalPhysicalMemory, HypervisorPresent
Get-CimInstance Win32_VideoController | Format-List Name, DriverVersion, CurrentHorizontalResolution, CurrentVerticalResolution, CurrentRefreshRate
docker version --format '{{.Server.Os}} {{.Server.Version}}'
```

## Runner contract

Implement a single Windows entry point that starts the fixture windows, container, two native senders, and native viewer, then collects results and stops the processes and container it created. Bind only the test ports, use disposable identities and storage, and record setup failures in the result directory. The options and run lengths below are **proposed benchmark defaults**.

```powershell
cargo run --release -p noise-bench -- run --scenario dual-4k120 --voice --one-way-ms 20 --warmup-seconds 15 --sample-seconds 60 --repeats 3 --output .\results\dual-4k120
```

Support the same command with `--scenario single-4k120` as a control. Use fixed-refresh, SDR, windowed synthetic content in both scenarios. HDR, variable-refresh workloads, and exclusive fullscreen need separate evidence. The benchmark has no subjective picture-quality gate.

For variable-refresh qualification, run a deterministic fixture that varies between 70 and 110 distinct source frames per second. Send at a fixed 120 fps and keep the original source ID on every repeat. Verify output cadence separately from fresh-frame delivery. For each path, divide the count of distinct source IDs first displayed within 75 ms by the actual number of distinct IDs shown at the source, including any missed by capture. For example, 5,400 distinct source frames in 7,200 output slots require 5,130 distinct on-time arrivals. Score each source with its own denominator.

Test a deliberate source hold longer than 250 ms as well as a viewer stall while the source advances. During continuous motion, keep the existing 250 ms visible-gap rule. When the viewer has caught up and the source deliberately holds its frame, pause the freeze timer until the next distinct source frame appears. Keep the timer running if a newer source frame is pending. Repetition at 120 fps cannot mask a delivery stall.

For launch HDR verification, run two distinct HDR fixtures with known near-black, diffuse-white, and highlight patches. Two native Windows viewers each watch both games side by side at 4K/120 in the same timed sample with voice active. One viewer uses physical HDR output and the other physical SDR output. Record the negotiated color format, transfer function, tone-mapping location, and actual output mode for each. Verify that highlights above SDR white stay distinguishable on the HDR output and that the SDR output maps the patches into its display range.

Score four paths independently per repeat: A→HDR, B→HDR, A→SDR, and B→SDR. Apply the same 20 ms transit condition to each. Run the two-stream scoring function once per viewer using that viewer's physical observations. Both results must pass in the same repeat. Store viewer ID and output mode with every observation. If either physical output or its measurements are unavailable, report the verified paths and mark mixed-output qualification incomplete.

Run both scenarios at **25, 50, and 100 Mbps of target video bitrate per stream**. Use explicitly capped links and publish a separate outcome for each profile. For the proposed runner, the dual scenario above sweeps all three profiles. As a reproducible starting point, allow 25% headroom for audio, transport overhead, and bursts. This is a test setting whose adequacy must be measured.

| Target video per stream | Uplink cap per sender | Shared server upload cap for two streams to one viewer | Viewer download cap |
| --- | --- | --- | --- |
| 25 Mbps | 31.25 Mbps | 62.5 Mbps | 62.5 Mbps |
| 50 Mbps | 62.5 Mbps | 125 Mbps | 125 Mbps |
| 100 Mbps | 125 Mbps | 250 Mbps | 250 Mbps |

For mixed HDR/SDR qualification, publish the actual topology and caps for both viewers. For example, if the container delivers a separate copy of each stream to each viewer at the same target bitrate, its four outgoing copies require double the one-viewer upload caps above. Each viewer still receives just two streams. If a sender publishes multiple renditions, budget and record its combined upload too.

For the single-stream control, use the same per-sender cap and halve the dual server and viewer caps. Record achieved video bitrate, total traffic at each shaper, queue size, burst allowance, subscriber count, codec, and hardware path. An uncongested diagnostic isolates pipeline capacity. A separate mid-run reduction in available bandwidth tests Auto adaptation. Choose the advertised minimum from passing measurements and state the tested bitrate, link caps, and viewer count alongside it.

### Auto adaptation test

For the separate Auto adaptation test, cap shared server upload, leave sender uploads unconstrained, and add a second viewer while voice is active. Have one viewer watch both streams and the other watch one. Record total video bitrate per viewer, quality per tile, visible gaps, and voice continuity before and after the join. Check that both viewers continue receiving playable video when feasible. Repeat with join order reversed to expose any first-viewer advantage. Keep these results separate from the one-viewer latency qualification.

Run `./scripts/test-native-playback.ps1 -AutoJoinOrder SingleFirst -SampleQuality -Seconds 60 -AssertDeadlines -CaptureTrace single.zip > single.json`. Repeat with `DualFirst` and a fresh output name. Both sources offer 50 Mbps. The server allocates a 67.5 Mbps video payload budget across the copies it forwards. Each viewer measures its own decoded pictures, independent window-capture output and decoded Opus in both directions. The first two seconds of Watch include every eligible source picture. Command-entry to first viewer readback also includes graphics and voice setup. Graphics phase durations can overlap.

For a change on a sender's own link, use `./scripts/test-native-playback.ps1 -UplinkStep -AutoUplink -Seconds 50 -AssertDeadlines -CaptureTrace uplink.zip > uplink.json`. Run the same command without `-AutoUplink` for the fixed-rate control. Only sender A's uplink changes, from 62.5 to 30 Mbps and back. The opt-in publisher adjusts its encoder ceiling using confirmed frame bytes and delay. If several frames are still outstanding beyond the observed round-trip time, it briefly reduces the encoder rate while continuing to send pictures. The publisher report counts these early reductions in `auto_uplink.early_queue_drains`. The report includes the interval around each change, received AV1 bitrate per tile, independent viewer capture and decoded voice. Recovery compares received AV1 with the original 50 Mbps offer. Verify either scenario with `python scripts/check-capture-trace.py REPORT.json TRACE.zip`.

For presented SDR playback the viewer begins creating its D3D11 device at command entry. Opening the render window consumes that device. The pinned video handshakes and voice setup can overlap graphics initialization. The first track subscription is sent at Watch, after the window is ready. The two NVDEC workers can allocate from the authenticated formats while the independent capture observer starts. The renderer receives its first decoded tiles once the observer is listening.

`command_startup` measures elapsed microseconds from entry to the viewer command. It records when the presentation and observer became ready, when Watch started and when each tile first appeared in viewer capture. `first_capture_after_watch_us` in each observer slot starts at Watch. A negative `connection_ready_relative_to_watch_us` means that the pinned transport was already connected at Watch. To check startup from the raw timestamps, add `--assert-startup --explain` to the trace checker. It scores the first two seconds for every observed tile, including a joining viewer, using the same 75 ms frame allowance and 250 ms gap limit.

On the Windows RTX 5090 bench, all 18 one-minute fixed-cadence SDR trials passed at 25, 50 and 100 Mbps per source, with three repeats per rate for both single and dual sources. The worst per-tile p95 from source Present to independent viewer-window capture was 52.6 ms. First capture after Watch took 61–91 ms across the matrix. Starting from fresh viewer command entry took 234–401 ms, including graphics and audio setup. Dual runs used two decoded 4K/120 streams, two 1080p viewer tiles, authenticated stereo switching and duplex voice. The per-trial reports, trace ZIPs and independent audits are under `results/ready-qualification-*`. [Reproduce the generated-window tests](#capture-real-generated-windows-windows)

### Manual bitrate override test

Send one stream with a 50 Mbps Manual target through a forwarding-only server with 75 Mbps total egress, one available rendition, and voice active. Start one viewer, then add another. Verify both receive playable video, voice stays connected, and measured total egress fits the cap after adaptation. The sender must stay in Manual mode and display the selected target, the lower effective target, and the server-upload reason. Remove the second viewer and verify recovery toward 50 Mbps. Report this as congestion behavior separately from the 4K/120 qualification.

Run `./scripts/test-native-playback.ps1 -AllocationStep -ObserveTiles -PaceBufferMs 6 -Seconds 40 -CaptureTrace manual.zip -AssertDeadlines`. The default 67.5 Mbps video payload budget leaves 7.5 Mbps of the 75 Mbps physical cap for voice, framing and bursts. `-AllocationPayloadKbps 75000` exercises the same line with no payload reserve. The two signed-in viewers have independent port classes under one server egress class. Each phase reports the publisher's requested and granted rates, the reason for a cap, complete one-second AV1 receive bins, link-class wire rates, verified decoder pixels and each direction of decoded PCM. The grant is available through the publisher's authenticated presence response. Save stdout as JSON and verify the phase measurements with `python scripts/check-capture-trace.py manual.json manual.zip`.

For generated capture runs the scorer also records the delay to the first verified viewer picture and the longest subsequent interval without a new distinct picture, including the sample tail. The harness flags a post-start interval above 100 ms as a software playback regression. A planned source hold earns credit only while the correct held picture is displayed. The existing 250 ms whole-window gate still includes startup.

### Run sequence

1. **Check capabilities.** Enumerate encoders and decoders and record the adapters actually used. Verify both sources can produce and the capture API can deliver distinct 4K frames at 120 Hz. Check each viewer decoder's input dimensions and count its unique outputs. If capture is limited to 60 Hz, try a verified 120 Hz virtual display for the source windows. Mark a run at the achieved rate if it remains lower.
2. **Generate identifiable frames.** Render a deterministic moving pattern with large binary patches identifying the run, stream, and frame. Add a checksum that detects unreadable markers. A and B use different seeds. Pace presentation against each source display's refresh and timestamp it on a monotonic clock. Reserve one ID per intended refresh before capture, nominally 7,200 per minute at 120 Hz. Record actual refresh and elapsed time. Distinguish missed fixture presents, missing captures, unreadable IDs, and frames superseded at the viewer. Verify cadence with the actual window placement, including occlusion. Read a small marker region asynchronously and measure the observer's overhead.
3. **Calibrate the path.** Run small timestamped probes over the media route before and during the workload. A suitable harness can split emulated transit into 10 ms per leg in each direction, accounting for underlying transit when calibrating to 20 ms total. Pipeline the delay for packets in flight. Report measured unloaded and loaded delay, jitter, packet loss, and any configured impairment. Preserve the applied delay in all latency measurements. Real queueing under load is part of the result. If the path cannot be calibrated, label the result diagnostic.
4. **Exercise the full client path.** Use normal capture, encoding, transport, decoding, and tile rendering. Verify both sources and subscriptions negotiate 3840 × 2160 at 120 fps. Keep two visible tiles and voice running throughout the dual sample. Identify frames from the decoded images as well as transport metadata, so packet receipt alone cannot establish delivery.
5. **Sample and repeat.** Warm up for 15 seconds, then measure 60 seconds. Stop generating measured IDs at the interval boundary and allow queued frames to arrive. Run three independent repeats for each scenario and report each separately. A changing adapter, codec, resolution, or display mode starts a new configuration.
6. **Exercise audio.** Keep a two-way call active between sender A and the viewer, with distinguishable markers in both directions. Pair a visible flash in each source with an application-audio pulse and record their source offset. Verify A's stereo audio and voice at the viewer, then switch to B outside the timed sample and verify that voice continues. Report the change in game audio/video offset at playback, voice latency in each direction, dropouts, and missing markers. Record whether the microphone stimulus entered through a device or through an in-process injection point.

## Measurements

Before timing the codec pipeline, send a calibration flow through the same container route at the combined target packet rate. Record loss and queue occupancy during bursts. Size the emulator queue for the intended bandwidth and delay, and distinguish emulator drops from encoder or viewer drops. Record swapchain queue depth and actual surface pixel dimensions on scaled displays.

For the software audio run, use isolated capture and playback endpoints for each role, with a distinct reference signal for every input. During a short screen-share check, play a known marker through Noise and a different marker through another app. Verify that only the other app's marker reaches the outgoing system-audio track. Record any routing, device-buffer, or instrumentation latency included in the result.

Use Windows' monotonic performance counter for host processes, convert timestamps to a common unit, and record its frequency. In VMs, establish a measured clock mapping and report its uncertainty before subtracting timestamps across machines. Container events can use local duration measurements. A single external observation clock is preferable for physical endpoint tests.

| Metric | Start and finish | Interpretation |
| --- | --- | --- |
| Source and decode rates | Unique source, captured, and decoded frame IDs per elapsed second, separately for A and B | Exposes a source stuck at 60 Hz, frame duplication, and loss before either tile reaches the screen |
| Software video latency | Source fixture presentation submission to matching decoded output, and separately to viewer tile presentation submission | Measures two software paths. Report both and include capture, encode, queue, and decode timings where available. |
| Display-to-display latency | First physically visible source marker to first physically visible matching marker in the viewer tile | Release measurement. Use a verified 120 Hz or faster physical display path and an external high-speed camera or equivalent optical instrument with a common clock. Observe both source markers and both viewer tiles during the dual run. Record sampling rate and timing uncertainty. |
| Software voice latency | Injected input marker to the matching output marker in captured playback PCM | Measures the instrumented audio path. Report the actual input and output boundaries. |
| Mouth-to-ear latency | Acoustic marker at the wired microphone to matching acoustic output from the listener's wired headphones | Release measurement. Select the headset path with open mic and Noise processing off. Use a shared-clock two-channel recorder or equivalent fixture and repeated markers while both videos play. Record active processing, marker count, missing markers, and uncertainty. |
| Host overhead | Compare a repeat of the two fixtures running alone with the streaming run | Publish fixture frame-time p99, CPU usage, GPU render/encode/decode use where available, and actual adapters. These results describe synthetic rendering on shared hardware. Gameplay overhead remains pending. |

For each source, report scheduled IDs, distinct source-visible IDs, and elapsed time. Verify the required source cadence before qualifying delivery. A missed source presentation is a fixture fault. Report the measured rate and mark an under-rate fixed-120 run diagnostic even when all its frames arrive on time.

For each stream, viewer, and repeat, divide the number of distinct source-visible IDs displayed on time at the viewer by **all distinct IDs observed on that source display**. A frame lost during capture, transport, decode, or presentation stays in the denominator. Report observed latency p50, p95, and maximum, the longest gap between distinct displayed frames, and missing, repeated, and late frames. Use nearest-rank percentiles and keep software timing separate. Where optical uncertainty crosses 75 ms, compute the on-time share counting ambiguous frames first as late and then as on time. If the two scores give different verdicts, the result is inconclusive. Each prescribed repeat must qualify independently. For audio, use all emitted test markers as the denominator.

**Visible freezes.** Fail a dual-stream repeat if either tile goes **more than 250 ms** without displaying a new source frame during the timed sample. Exactly 250 ms is allowed. Include the interval from sample start to the first new frame and from the last new frame to sample end. Repeated IDs do not restart the timer. Record the worst gap per tile at full timestamp precision. If observation uncertainty straddles the limit, mark the result inconclusive.

For physical video tests, position source and viewer markers at matched scanline heights or measure the scanout offset. Log estimated OS display times where available as an additional software checkpoint. A virtual-only source cannot produce an optical start event. For the single-host report, disclose the shared GPU load and the absence of a residential link, and record the Docker backend, network mode, and probe route. These conditions can change the measured latency in either direction.

## Results and review

Each run directory should contain a machine-readable configuration, raw timestamped frame and audio-marker records, a resource timeline, and a short summary. Record the Noise revision, OS, display mode, driver, actual adapters, encoder settings, requested and measured bitrate, transport, measured network conditions, and whether endpoints shared hardware.

Save the fixture seeds, display and window layout, shaper interfaces and directions, and measured probe results. Identify the queue shared by all subscriptions on server egress. Verify both tiles' presentation cadence independently of source and decoder cadence.

If offline sync enters v1, repeat the media-only baseline with an empty client cache, then with reconnect catch-up and queued attachment transfers. Compare voice dropouts and latency, per-tile freezes and deadline misses, sync completion time, and network and disk queues. Record cache size and transfer concurrency so the paired workload can be reproduced.

The frame records must identify the repeat, stream, frame ID, scheduled time, source presentation submission, capture, encoder output, decode completion, and viewer presentation submission. Leave missing observations empty. Physical measurements, when available, add separate observed source and viewer times. Preserve raw data so reviewers can recompute the score.

**Scoring example.** If each source physically shows 7,200 distinct frames in 60 seconds, each needs at least 6,840 on-time arrivals. If the viewer sees 7,000 on time in each tile but tile B freezes for 500 ms, the dual run fails. The function checks the two tiles of one viewer using each source's measured count. Endpoint evidence, timing uncertainty, cadence, voice, and network checks still apply.

```powershell
function Test-NoiseDualVideo {
    param(
        [Parameter(Mandatory)][ValidateRange(1, 2147483647)][int]$SourceVisibleA,
        [Parameter(Mandatory)][ValidateRange(1, 2147483647)][int]$SourceVisibleB,
        [Parameter(Mandatory)][int]$OnTimeA,
        [Parameter(Mandatory)][int]$OnTimeB,
        [Parameter(Mandatory)][ValidateRange(0, 2147483647)][decimal]$LongestGapMsA,
        [Parameter(Mandatory)][ValidateRange(0, 2147483647)][decimal]$LongestGapMsB
    )
    if ($OnTimeA -lt 0 -or $OnTimeA -gt $SourceVisibleA -or $OnTimeB -lt 0 -or $OnTimeB -gt $SourceVisibleB) {
        throw 'Each on-time count must be between zero and its source-visible count.'
    }
    $minimumA = [math]::Ceiling(0.95 * $SourceVisibleA)
    $minimumB = [math]::Ceiling(0.95 * $SourceVisibleB)
    $deadlineMet = $OnTimeA -ge $minimumA -and $OnTimeB -ge $minimumB
    $freezeLimitMet = $LongestGapMsA -le 250 -and $LongestGapMsB -le 250
    [pscustomobject]@{
        MinimumOnTimeA = $minimumA
        MinimumOnTimeB = $minimumB
        DualDeadlineMet = $deadlineMet
        FreezeLimitMet = $freezeLimitMet
        DualVideoCriteriaMet = $deadlineMet -and $freezeLimitMet
    }
}
Test-NoiseDualVideo -SourceVisibleA 7200 -SourceVisibleB 7200 -OnTimeA 7000 -OnTimeB 7000 -LongestGapMsA 20 -LongestGapMsB 500
```

| Result | Evidence required |
| --- | --- |
| Local pipeline demonstrated | Both streams sustain distinct 4K/120 capture and decode with voice active. Report separate software timings, unique-frame rates, and resource use. Disclose any presentation limit. |
| Video launch criteria met on the tested configuration | Source cadence and network conditions qualify. Physical observations show at least 95% of each source's distinct visible frames reaching its viewer within 75 ms. In every dual repeat, both streams also stay within the 250 ms freeze limit. Report the single-stream control as well. |
| Mixed HDR/SDR launch criteria met | Both viewers pass the video criteria concurrently in every repeat, and physical output verifies HDR on one viewer and correct tone-mapped SDR on the other. Local tone mapping on the SDR viewer qualifies with a forwarding-only server. Measure through physical display so conversion time counts on both SDR paths. |
| Voice launch criterion met on the tested configuration | During dual playback, at least 95% of acoustic markers reach the wired output within 75 ms under the agreed network conditions. |
| Partial or inconclusive | State the highest verified stage and the reason the next stage could not be verified. Examples include 60 Hz source capture, 60 Hz physical output, missing optical or acoustic observations, or timing uncertainty that straddles the limit. |

**First result to publish on this PC.** Report both streams' actual capture and decode rates, each latency distribution, and the active source and viewer display modes. Physical display latency requires observations of both screens. Publish synthetic overhead separately and defer a numerical gameplay-overhead threshold until gameplay measurements exist.
