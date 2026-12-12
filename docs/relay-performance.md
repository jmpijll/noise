# Native relay calibration

Noise offers a pinned native TCP transport for Windows clients connecting through Docker Desktop's published port. The host selects it with `NOISE_NATIVE_TRANSPORT=tcp` and publishes the native TCP port. The invite selects the same transport on the client. The direct Linux bridge uses UDP by default. [Host setup](backend.md#native-transport-on-windows-docker-desktop)

## Run the relay on Windows with Docker

The calibration room isolates transport measurements from account data. This example runs a direct UDP control. Build the `noise-server:dev` image and `noise-probe` as in the [Windows host quick start](backend.md#run-a-host-on-windows-with-docker), then initialize a separate volume, run the relay, and export its test credentials.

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

[Capture-to-display benchmark](media-benchmark.md) · [v1 design](v1-design.md) · [Feasibility research](research-notes.md)

## Signed-in dual HDR playback on Windows

Two independent 3840×2160/120 AV1 publishers sent generated PQ scenes through the Linux container. Two members watched both sources, one decoding PQ and one tone-mapping to an SDR swap chain. Bidirectional Opus ran throughout. Each one-minute trial had 10 ms of shaped delay on each leg. Video timing includes missed source slots and the cold Watch gap. The RTX 5090 supplied encode and decode on Windows.

| Requested Mbps per source | SDR source-to-Present p95, tiles A/B | Longest SDR tile gap | Strict source colour across both viewers |
| ---: | ---: | ---: | --- |
| 25 | 37.68 / 38.53 ms | 166.38 ms | One SDR picture on tile B exceeded tolerance |
| 50 | 38.53 / 38.37 ms | 155.24 ms | Passed |
| 100 | 45.56 / 45.62 ms | 162.88 ms | Passed |

All four decoded paths met the 75 ms and 250 ms targets at every rate. The SDR backbuffer agreed with the decoded colour reference within one RGB code. The PQ viewer was measured at decoded output. Physical HDR scanout and headset-to-headset acoustic latency remain open.

```powershell
./scripts/test-native-playback.ps1 -MixedHdr -MixedPresentation Sdr -ShapeLink -Fps 120 -Mbps 25 -Seconds 60 -AssertDeadlines
```

Repeat with 50 and 100 Mbps. The script writes a fresh local report with the per-track counters. [Benchmark procedure](media-benchmark.md)

## Cold first frame on Windows through Docker Desktop

### Clocked input and live decoded pixels

For a cold run with live NVIDIA encoders and decoders on Windows, use the command below. The source produces two different full-resolution SDR scenes. Each has moving foreground objects, fine texture and a pixel-encoded frame ID. The transmitter can request a new AV1 random-access frame on the next hardware encode. The viewer decodes the full bitstream, scales the output to 640×360 on the GPU and reads a 512×16 luma region. Each track is scored independently from scheduled frame zero, with codec and connection setup also reported separately. FFmpeg and FFprobe verify the received recordings after the timed run.

```powershell
./scripts/measure-relay.ps1 -Origin Windows -Payload AV1 -Av1Mode clocked -NativeEncode -NativeDecode -Transport tcp -TcpCongestion reno -Profiles 25,50,100 -Av1WarmupSeconds 0 -Seconds 60 -Repeats 3
```

The Windows route has a shared ingress cap and a shared egress cap, each 2.5 times the per-stream target. At 50 Mbps the two streams share 125 Mbps in each direction. The Linux network namespace adds 10 ms on ingress and 10 ms on egress. The Windows client reaches it through Docker Desktop's published TCP port. Each run writes the applied settings, executable hash, image IDs, queue samples and per-trial JSON under `results/noise-relay-*`. Use the setup-to-pixel fields for the time a newly started session takes, and the scheduled-to-pixel fields for the per-frame deadlines. Monitor scanout and physical audio require separate instrumentation.

To compare the FFmpeg live encoder and decoder, use this command.

```powershell
./scripts/measure-relay.ps1 -Origin Windows -Payload AV1 -Av1Mode clocked -LiveDecode -Transport tcp -TcpCongestion reno -Profiles 50 -Av1WarmupSeconds 0 -Seconds 60 -Repeats 3
```

This mode releases numbered NV12 images to two encoders on the Windows monotonic clock. The default moving textures are 640×360 and are enlarged before 4K encoding. With `-NativeDetail`, each FFmpeg process scrolls a distinct seeded texture at the encoded resolution and takes its frame ID from the clocked input. The source timestamp marks the availability of the numbered input, before composition and encoding. The viewer reads the source track, 16-bit frame ID and check byte from decoded pixels and checks the sequence against every frame submitted to its decoder. CUVID scales the decoded surface to 640×360 on the GPU before readback. The observer reads a 512×16 luma strip. Desktop capture, presentation and physical display timing require separate measurements.

In the JSON, `phase_2_publishers` reports source timing, encoder output and publisher queue time. Each `live_decode` entry records the first pixel and its source ID, p95 latency from raw source to decoded pixels, p95 from decoder input to pixels and the longest interval without new pixels in the sample. `setup_to_first_pixel_us` also includes encoder process startup and native connection setup. All scheduled frames count toward the 75 ms deadline. The process exits unsuccessfully on invalid IDs, fewer than 95% of frames on time or a gap over 250 ms on either track. Capture APIs, OS composition and monitor scanout need their own measurements.

The clocked NVENC source uses one frame of VBV buffering. Its default periodic keyframe interval is approximately 125 ms. A new viewer or one recovering from loss can resume at a periodic keyframe. Use `-Av1Gop 60` to reproduce the initial half-second interval at 120 fps. The generated sources, recordings and pixel reports all stay on the benchmark host.

To reproduce a loss at a known point, add `-DropAv1Frame 421 -Av1WarmupSeconds 3 -Seconds 4 -Profiles 25 -Repeats 1` and repeat with GOPs of 60 and 15. Frame 420 is a keyframe in both streams. Dropping its first dependent frame on track 1 produced a 497 ms gap with the longer GOP and a 122 ms gap with the shorter GOP in the Windows test. The decoded ID check passed in both trials. The longer gap failed the independent continuity check.

The Windows live-pixel runner selects NVENC and CUVID explicitly. The standalone probe's automatic codec selection first encodes a synthetic sample and checks the live decoder when requested. Its setup timing includes this capability check. For the first decoded picture, compare the source encoder's first output, the publisher submission and viewer arrival of the first usable frame, its decoder-input timestamp and its pixel observation. These timestamps share the Windows monotonic clock.

On November 30, 2026, a pair of native-resolution synthetic sources passed one 60-second run per bitrate after three seconds of warmup. All 43,200 scheduled pictures were observed within 75 ms across the 25, 50 and 100 Mbps trials. The largest scored gap was 47.0 ms. The configured one-way network delay was 20 ms through the container. In a separate 100 Mbps trial scored from frame zero, scheduled-to-pixel p95 was 52.5/53.1 ms but first pixels took 338.8/299.5 ms. Both tracks failed the 250 ms continuity requirement. The warm sweep and cold trial are saved locally in `results/noise-relay-ad38c69b146d4f928f9ebbbea152928b` and `results/noise-relay-674293a5ea194d0db6da188ff175870a`.

### Prerecorded relay reference

The default AV1 source replays frames prepared before the test. To exercise both hardware encoders during transport, add `-Av1Mode streamed` to the Windows command below. This mode feeds two distinct synthetic sources through FFmpeg. Its publisher report includes `encoder_output_to_submission_p95_us`, the 95th percentile from reading a complete encoded frame off the FFmpeg pipe to submitting it for relay delivery. This includes waiting for its scheduled send time. FFmpeg can prepare frames ahead of that schedule. Capture-to-display qualification needs timestamps at the source and display, plus real-time decoder output.

Start the clock at the first scheduled AV1 frame on newly joined connections. Finish when the viewer has an independent frame and its AV1 sequence header ready for decode. Both 4K/120 sources start together. The test includes the initial wait in each stream's 250 ms maximum gap and counts every scheduled frame toward the 75 ms deadline. Connection setup and display scanout have separate clocks.

```powershell
./scripts/measure-relay.ps1 -Origin Windows -Payload AV1 -Transport tcp -TcpCongestion reno -Av1WarmupSeconds 0 -Profiles 25,50,100 -Seconds 60 -Repeats 3
```

The largest keyframes in the two 100 Mbps fixtures measured 220 and 257 kB. The Windows Docker example selects Reno on the Linux relay's outer TCP listener. The default inner QUIC CUBIC window fits 32 carrier records (256 KiB), and both publishers and the relay schedule keyframes ahead of dependent video frames. Control streams retain higher priority.

In an early 100 Mbps comparison, switching the outer listener to Reno brought first decoder input down to 374–417 ms. Each stream still started on a replacement keyframe at sequence 30 or 40. That result prompted the changes to initial keyframe delivery and receiver ordering. The two diagnostic runs are in `results/noise-relay-45dd24ef9f5743b0b011434d73145da9/`.

Each receiving connection allows 16 frame deliveries in flight. The initial encoded keyframe has up to 225 ms for publisher delivery. The relay allows a cold track's first keyframe to wait for a slot within a 225 ms budget shared by reading and forwarding. For the first half-second of media, a lost dependent frame can trigger early repair on the affected subscription. An ordinary frame keeps its 75 ms forwarding limit. The score measures every frame against the same 75 ms deadline from its scheduled source time.

The JSON fields `first_decoder_input_after_start_us` and `first_decoder_input_sequence` identify the first usable frame on each track. A sequence of zero means the viewer received the original keyframe. With zero warmup, `decoder_input_max_gap_start_us` is zero for an initial blackout and positive for a later stall. The harness decodes both saved streams after the trial to verify bitstream integrity.

The TCP viewer opens its two video connections and its voice connection concurrently. The report records the time from the first dial until all subscriptions are ready in `phase_2_viewer.receiver_join_us`. All flows cross the same two shaped interfaces and share their aggregate caps. For a matched comparison, `-SharedViewer -SeparateVoiceReceiver` puts both games on one receiving connection while keeping voice separate. With `-SharedViewer` alone, voice also uses the video connection. Add `-ShareVoiceCarrier` to put voice on publisher A's TCP connection as well. The JSON records each choice, the time of the first voice marker and how many of the first 50 met their deadline.

On this Windows bench, the reviewed implementation passed all nine one-minute trials with zero warmup. Both 3840×2160, 120 fps streams started on their original keyframe in every trial. Each first-frame range covers six starts, two streams across three trials. The p95, gap and on-time percentage below show the worst individual track at each bitrate. All archived streams passed the offline decode integrity checks.

| Mbps per stream | First frame before | First frame with cold-start changes | Worst video p95 | Longest gap including startup | Lowest share of scheduled frames on time |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 25 | 67–97 ms | 67–81 ms | 39.2 ms | 80.9 ms | 99.38% |
| 50 | 482–923 ms | 115–136 ms | 36.4 ms | 136.0 ms | 99.18% |
| 100 | 1,540–1,812 ms | 196–218 ms | 37.2 ms | 218.1 ms | 99.53% |

The earlier build measured first-frame latency from the same scheduled start but excluded three seconds from the delivery score. The new trials capped aggregate ingress and egress at 62.5, 125 and 250 Mbps respectively, with 10 ms added on each leg through the relay. Establishing the viewer's subscriptions took 89–101 ms before the media clock started. Detailed reports, queue samples, image identifiers and host counters are in `results/noise-relay-a8c0cc751d7b4671996b54f72f7aca16/`.

All 27,000 synthetic voice markers arrived, with 26,982 within 75 ms. The first marker arrived in 22.1–23.1 ms. At 25, 50 and 100 Mbps per game, the worst voice p95 was 35.5, 33.2 and 32.8 ms respectively. All 18 late markers occurred in the first second of a trial, six at 25 Mbps and twelve at 50 Mbps. The voice score covers the transport from scheduled publication to receipt. Measuring microphone input and headphone output requires the acoustic benchmark.

During development, a version that received both games and voice over one TCP connection passed nine one-minute cold trials. A later repeat of the 100 Mbps profile exposed a 251.821 ms gap after a first keyframe that arrived in 185.630 ms. A separate voice connection brought all 50 first-second markers inside 75 ms in a subsequent 100 Mbps sample, while one game still took 251.439 ms to start. Both samples failed the video continuity rule. These runs motivated per-subscription repair and independent receiving sockets. The original reports are in `results/noise-relay-a30922fdfaa24d9db886311ab04437ce/`, `results/noise-relay-f78c9a3fa0c8420bae77bbb9285d0ad8/` and `results/noise-relay-18e9220321f74756ae0db4bb6614dedb/`.

## Earlier Windows published-port measurements with a three-second warmup

On November 29, 2026, the final Windows TCP sweep passed all nine one-minute trials. The earlier Windows published UDP sweep passed one of nine. At each bitrate the TCP runs delivered all 43,200 scheduled frames to decoder input and all 9,000 synthetic voice markers within 75 ms. The longest interval between decoder-ready frames across all nine trials was 35.35 ms.

| Mbps per stream | UDP trials passed | TCP trials passed | Worst TCP video p95 | Longest TCP gap | Worst TCP voice p95 | Time to first decoder-ready frame |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 25 | 1/3 | 3/3 | 37.8 ms | 35.35 ms | 35.1 ms | 0.067–0.097 s |
| 50 | 0/3 | 3/3 | 36.1 ms | 33.78 ms | 32.9 ms | 0.482–0.923 s |
| 100 | 0/3 | 3/3 | 36.8 ms | 34.55 ms | 33.3 ms | 1.540–1.812 s |

Each video p95 is the highest of the six individual track p95s at that bitrate. Startup is measured separately from the one-minute sample, which begins after three seconds of warmup. At 100 Mbps per stream the host had a shared 250 Mbps cap in each direction. The earlier exploratory TCP sweep and the offload controls are described below. Full JSON, queue samples and counters for the final build are in `results/noise-relay-f43fd6f63bb2416ca14c578ffb9af465/`.

```powershell
./scripts/measure-relay.ps1 -Origin Windows -Payload AV1 -Transport tcp -Profiles 25,50,100 -Seconds 60 -Repeats 3
```

The Windows publishers and viewer share a monotonic clock. Two different pre-encoded 3840 × 2160 SDR AV1 sources run at 120 fps while a third publisher sends voice markers. A passing minute requires both streams to deliver at least 6,840 of 7,200 scheduled frames at decoder input within 75 ms, neither stream to have a gap over 250 ms, and at least 2,850 of 3,000 voice markers to arrive within 75 ms. Both saved AV1 streams must also decode cleanly. The same criteria apply to the UDP results below.

The Windows tests cap aggregate ingress and egress separately at 62.5, 125 or 250 Mbps, with 10 ms of delay applied to each leg at the container. Docker Desktop can buffer the TCP connection between the Windows endpoint and the shaped interfaces. Noise uses 8,192-byte inner QUIC packets in TCP mode. The operating system segments the outer TCP traffic. These measurements include Windows scheduling and Docker Desktop forwarding. They establish performance through the local published port under the stated caps. Separate measurements are needed for lossy home internet connections, physical microphone-to-headphone latency and capture-to-display latency.

The harness records transport selection, image IDs, kernel counters, per-second queue samples and relay statistics in the run directory. For an offload control, add `-DisableShaperOffload`. It disables TSO, GSO and GRO on both shaped container interfaces and saves the resulting settings. Kernel TCP counters cover the endpoint that reports them. Windows counters include other applications, and the outer proxy's ingress retransmissions have no dedicated counter here.

In the initial TCP sweep, eight of nine one-minute trials passed. All three 100 Mbps trials delivered 7,200 frames on each track and 3,000 voice markers within 75 ms. The third 50 Mbps trial failed continuity with gaps of 323 and 319 ms, despite 7,064 and 7,066 frames meeting the deadline. A local build and test run overlapped that trial. During one second the observed shaped ingress fell to 6.1 MB from about 13 MB. Both publishers reported zero QUIC congestion events. These observations cannot isolate the stall to a specific component.

The probe hands decoder-ready frames to a bounded recording queue per track. A dedicated writer archives each stream for offline decode. A full queue or an incomplete archive fails the run. The JSON records scheduling delays in each publisher and the viewer, and the time from the first scheduled source frame to the first decodable frame on each track. For this earlier sweep the native TCP path started its inner CUBIC window at ten 8 KiB records. Its previous startup window fit only one full-sized record. In the initial 100 Mbps sweep the decoder accepted 153–171 of each track's 360 warmup frames before the scored minute began.

### Offload control at 100 Mbps per stream

With segmentation and receive offloads disabled on both shaped interfaces, Windows and Linux each delivered all 14,400 frames and all 3,000 voice markers within 75 ms in one scored minute. The Windows route retained its shared 250 Mbps cap in each direction. The Linux bridge used the same aggregate egress cap and a separate 125 Mbps ingress cap per video publisher.

| Probe route | Decoder-input p95, A / B | Longest decoder-input gap, A / B | First decoder-ready frame after source start, A / B |
| --- | ---: | ---: | ---: |
| Windows published TCP | 36.3 / 36.1 ms | 33.8 / 30.1 ms | 1.689 / 1.692 s |
| Linux bridge TCP | 38.7 / 38.2 ms | 37.7 / 30.8 ms | 0.394 / 0.322 s |

Use `./scripts/measure-relay.ps1 -Origin Both -Transport tcp -Payload AV1 -Profiles 100 -Seconds 60 -Repeats 1 -DisableShaperOffload` for the same offload control. The first-picture measurement ends when an in-order keyframe can be submitted to the decoder. In this earlier control, cold startup was slower on the Windows published path.

## Reproduce the fixed-size UDP measurement

```powershell
./scripts/measure-relay.ps1 -Origin Both -Seconds 60 -Repeats 1
```

The script builds release binaries and launches an isolated container network. It creates two publishers with separate UDP sockets, one additional publisher sending 160-byte voice markers at 50 Hz, and a viewer subscribed to all three. Each video publisher generates 120 distinct fixed-size payloads per second. The probe uses one monotonic clock from scheduled generation to receipt of a complete frame. It counts a missing frame as a missed deadline. The p95 column below includes received frames only. The deadline count uses every scheduled frame.

The fixed-size probes warm up for five seconds. The AV1 probe uses three seconds. The shaper adds 10 ms on server ingress and 10 ms on egress. Egress is capped at 2.5 times the per-stream payload target. On the Linux bridge each publisher has its own 1.25× ingress cap. On the Windows published route NAT rewrites ports, so the incoming publishers share a 2.5× cap. Each netem queue is limited to 4,096 kernel packets. With offloads enabled, a kernel packet can represent several wire segments. The harness saves queue and kernel counters before and after each sample and records the ingress and egress queue backlog once per second in `*-queues.jsonl`. Shorter spikes can occur between samples. Raw output is saved under `results/noise-relay-<run-id>/`.

## Results on this machine

One 60-second sample per cell, 7,200 scheduled frames per stream and 3,000 voice markers. Docker Desktop 29.4.1 engine on WSL2 kernel 6.18.33.2, Intel i7-14700K, Windows host. Relay calibration image `sha256:87831792b6b8c0a69fbe4cd78f250c5821d2f79e72af7b0e87a2f6d4ac98533d`. QUIC used CUBIC. Windows sent to the loopback-published UDP port. Linux sent directly to the relay container IP.

| Probe route | Mbps per stream | Frames within 75 ms, A / B | Received-frame p95, A / B | Longest gap, A / B | Voice within 75 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Linux bridge | 25 | 7,200 / 7,200 | 36.1 / 36.0 ms | 35.4 / 32.0 ms | 3,000 |
| Linux bridge | 50 | 7,200 / 7,200 | 35.9 / 35.8 ms | 35.2 / 31.5 ms | 3,000 |
| Linux bridge | 100 | 7,200 / 7,200 | 35.7 / 35.7 ms | 35.3 / 33.6 ms | 3,000 |
| Windows published UDP | 25 | 7,200 / 7,200 | 35.5 / 35.4 ms | 31.2 / 34.7 ms | 3,000 |
| Windows published UDP | 50 | 6,140 / 7,123 | 84.5 / 40.4 ms | 48.5 / 37.7 ms | 3,000 |
| Windows published UDP | 100 | 577 / 265 | 100.2 / 101.3 ms | 234.7 / 1,869.3 ms | 2,999 |

The Windows 100 Mbps senders reported 183 and 202 QUIC packets declared lost. The container shapers reported zero queue drops. The two routes differ in client OS, scheduling, network translation and ingress shaping, so this experiment cannot attribute the misses to one forwarding component. Short experiments with BBR on the publishers, disabling segmentation offload, spreading frame writes, and changing ACK behavior failed to produce a repeatable high-profile pass.

These measurements cover transport. They omit capture, encoding, decoding, display scanout, microphone capture and headphone playback. The fixture's equal-size frames also omit codec keyframe spikes and inter-frame dependencies. A loss of raw datagrams in the original implementation made whole video frames particularly fragile. The current relay gives each frame its own recoverable QUIC stream and bounds its lifetime and viewer backlog. The release qualification still requires the optical, electrical, HDR/SDR, and repeated-run measurements in the [media benchmark](media-benchmark.md).

### Same-machine controls

With the native Windows server and client on unshaped loopback at 100 Mbps per stream, both streams delivered 7,200 of 7,200 frames within 75 ms. Received-frame p95 was 3.35 / 3.34 ms. Each stream's longest gap was under 11 ms and all 3,000 voice markers arrived within 75 ms. This control removes both the container boundary and the emulated link delay.

The product host also ran the two-track probe with authenticated channel membership at 25 Mbps per stream through the shaped Windows published port. The following pair used five seconds of warmup and a 15-second sample. Both runs delivered all 1,800 scheduled frames on each track and all 750 voice markers within 75 ms.

| Concurrent work | Received-frame p95, A / B | Longest gap, A / B |
| --- | ---: | ---: |
| Media only | 35.8 / 35.7 ms | 35.4 / 32.0 ms |
| Repeated download of a retained 256 KiB file | 38.9 / 38.7 ms | 31.7 / 35.4 ms |

The second run transferred 2,031,616 bytes of attachment data across warmup and sampling. This measures one client reading an attachment. A full reconnect with several cold caches remains a separate workload.

The final TCP build also ran this workload through the regular member host. A Windows owner redeemed a pinned TCP invite, uploaded a 256 KiB file, and watched two fixed-payload 100 Mbps tracks through the published container port while repeatedly downloading the attachment on a separate connection. With the 250 Mbps caps and 20 ms configured delay, both tracks delivered all 1,800 frames within 75 ms in the 15-second sample. Complete-frame p95 was 35.13 / 35.08 ms, the longest gaps were 29.45 / 33.00 ms and all 750 voice markers met the deadline. Eight downloads totaling 2 MiB completed across warmup and sampling. The AV1 decoder-input results above use the dedicated calibration room.

## Hardware AV1 through the published Windows UDP port

```powershell
./scripts/measure-relay.ps1 -Origin Windows -Payload AV1 -Seconds 8 -Repeats 1
```

The RTX 5090 encoded two different two-second SDR fixtures with FFmpeg 8.0.1 and AV1 NVENC. The probe replayed these compressed frames at 3840 × 2160 and 120 fps per track through the same ingress and egress shaping. It measured transport arrival and when in-order, independently recoverable video could be submitted to a decoder. It then used FFmpeg to decode the saved streams and compared image hashes. Encoding and physical display time fall outside the measured interval.

One trial per bitrate, with three seconds of warmup, 960 scheduled frames **per track**, and 400 synthetic voice markers. All tracks needed at least 912 frames at decoder input within 75 ms and a maximum decoder-input gap of 250 ms. Empty output counts as a gap for the entire sample.

| Mbps per track | Complete frames received within 75 ms, A / B | Decoder input within 75 ms, A / B | Maximum decoder-input gap, A / B | Voice markers within 75 ms | Decoded both streams | Sample verdict |
| ---: | ---: | ---: | ---: | ---: | --- | --- |
| 25 | 960 / 956 | 960 / 921 | 34 / 119 ms | 400 | Yes | Pass |
| 50 | 628 / 864 | 464 / 779 | 1,668 / 711 ms | 400 | Yes | Fail |
| 100 | 0 / 0 | 0 / 0 | 8,000 / 8,000 ms | 399 | No | Fail |

A late or missing reference frame can hold up subsequent frames that arrive promptly. At 50 Mbps the saved AV1 on both tracks still decoded cleanly, while the viewer missed both continuity and timing requirements. At 100 Mbps neither track acquired a usable keyframe in this trial.

The viewer now retries a keyframe request after 100 ms if the first request or replacement frame is lost. Repeating the same eight-second sweep produced decodable video on both tracks at every profile. At 25 Mbps, 959 / 935 frames reached decoder input within 75 ms and the longest gaps were 49 / 120 ms. At 50 Mbps, 841 / 949 made the deadline, with gaps of 153 / 102 ms. At 100 Mbps only 1 / 0 made the deadline, with gaps of 1,135 / 1,670 ms. The 25 Mbps sample passed again. Loss and scheduling varied between runs, so the change in counts cannot be attributed solely to the retry. A release bandwidth minimum needs repeated successful measurements including capture, real-time decode, and presentation.

### One-minute AV1 repeats across all three profiles

The longer test used the same two-second fixtures, 20 ms of configured path delay, and the Windows-to-Docker published UDP route. The shared link cap in each direction was 62.5, 125 or 250 Mbps for the respective profiles. Each repeat scheduled 7,200 frames per stream and 3,000 synthetic voice markers. Each stream needed at least 6,840 frames within 75 ms and a maximum gap of 250 ms. At least 2,850 voice markers had to arrive within 75 ms. Both saved AV1 streams decoded in every repeat.

| Mbps per stream | Repeat | Frames at decoder input within 75 ms, A / B | Longest decoder-input gap, A / B | Voice markers within 75 ms | Result |
| ---: | ---: | ---: | ---: | ---: | --- |
| 25 | 1 | 5,071 / 5,029 | 5,819 / 3,561 ms | 2,677 | Fail |
| 25 | 2 | 7,022 / 6,894 | 206 / 333 ms | 2,988 | Fail on stream B continuity |
| 25 | 3 | 7,188 / 7,125 | 100 / 123 ms | 3,000 | Pass |
| 50 | 1 | 6,236 / 5,375 | 466 / 699 ms | 3,000 | Fail |
| 50 | 2 | 5,760 / 5,999 | 502 / 1,080 ms | 3,000 | Fail |
| 50 | 3 | 4,195 / 3,974 | 10,510 / 6,795 ms | 2,808 | Fail |
| 100 | 1 | 219 / 346 | 4,015 / 6,179 ms | 3,000 | Fail |
| 100 | 2 | 269 / 306 | 3,216 / 4,107 ms | 3,000 | Fail |
| 100 | 3 | 1 / 512 | 3,313 / 1,630 ms | 3,000 | Fail |

At 25 Mbps in repeat 1, the publishers logged 1,124 and 1,096 failed frame sends. At 50 and 100 Mbps the largest egress backlogs sampled at one-second intervals were 406 and 554 kB, respectively. The measured shapers reported zero drops. The source, viewer, Docker Desktop, and build workloads shared this PC. The cause of the missed deadlines remains open. Reproduce with `./scripts/measure-relay.ps1 -Origin Windows -Payload AV1 -Profiles 25,50,100 -Seconds 60 -Repeats 3`.

Across the three 100 Mbps trials the Windows senders each logged 5,362–6,844 frame-send failures, 60–68 QUIC congestion events, and 561–614 keyframe requests over warmup and sampling. A view can resume decoding at a new keyframe after reference data is lost. Those larger repair frames also consume bandwidth. The counts identify where to trace the failing path. They do not establish which event occurred first.

### Linux bridge with hardware AV1

The same probe ran in a GPU-enabled Linux container connected directly to the relay container's bridge. It used the RTX 5090, FFmpeg 6.1, two distinct 4K/120 AV1 fixtures, separate capped publisher sockets, the same 20 ms configured path delay, and one 60-second sample per profile. Both saved streams passed hardware decode and pixel-hash verification in every sample.

| Mbps per stream | Frames at decoder input within 75 ms, A / B | Decoder-input latency p95, A / B | Longest decoder-input gap, A / B | Voice markers within 75 ms |
| ---: | ---: | ---: | ---: | ---: |
| 25 | 7,200 / 7,200 | 37.7 / 40.0 ms | 34.1 / 33.0 ms | 3,000 / 3,000 |
| 50 | 7,200 / 7,200 | 36.6 / 38.2 ms | 31.8 / 35.5 ms | 3,000 / 3,000 |
| 100 | 7,200 / 7,200 | 39.4 / 37.9 ms | 39.4 / 31.2 ms | 3,000 / 3,000 |

At 100 Mbps each Linux publisher received three keyframe requests across warmup and sampling. This comparison retains the container relay and variable-size AV1 frames, and changes the endpoint OS, network path, ingress shaping and FFmpeg version together. It shows the relay can sustain this workload on the bridge. Isolating the Windows failure still requires a matched path test. Reproduce with `./scripts/measure-relay.ps1 -Origin Linux -Payload AV1 -Profiles 25,50,100 -Seconds 60 -Repeats 1`.

## Browser and GPU interoperability

Chrome and Edge on Windows exchanged live VP8 video and Opus audio through the host. The browser checks inspect the negotiated inbound codec, decoded-frame progression, changing pixels, and nonzero audio. Both browsers also decoded an AV1 track published by a native sender. Removing a member stopped its media and allowed another participant to reclaim the tracks.

On the RTX 5090, a native sender published a moving 640×360, 30 fps, BT.709 AV1 stream through the GPU container. A second viewer requested 320×180 at 15 fps and 600 kbps. In the final run Chrome and Edge passed 88 checks in total. In each browser's 2.5-second sample, the original viewer decoded 77 frames and the second decoded 39. Both pictures changed. Browser counters measured 580 kbps in Chrome and 610 kbps in Edge for the smaller stream. Cold startup, including hardware capability detection, took 10.7 and 11.2 seconds. Once the second browser connected, its first picture appeared after 108 and 433 ms respectively. Signing out the source removed both tracks. These measurements cover startup and interoperability. Frame latency during ongoing playback needs the separate 4K test.

The derived stream preserves source timestamps through rate conversion. In a separate test, a source with ten seconds of moving video and a three-second gap yielded 150 output frames at 15 fps and about 605 kbps during motion on both Windows FFmpeg 8.0.1 and container FFmpeg 6.1. A GPU integration test also checks the gap after the output passes through the relay.

Run `./scripts/test-browser-media.ps1 -Browser both -ContainerImage noise-server:gpu -GpuRendition` after building the GPU image. The same test also runs against a native Windows server when the image argument is omitted.

The GPU container passed all 88 Chrome and Edge checks again with `NOISE_NATIVE_TRANSPORT=tcp`. The native AV1 publisher used the published TCP port. Browser calls used WebRTC over UDP, and both the original AV1 stream and its 320×180 GPU rendition advanced. The smaller stream measured 596 kbps in Chrome and 600 kbps in Edge against a 600 kbps target. Revoking the source session stopped delivery of both tracks.

With background GPU detection, Chrome and Edge passed all 88 checks on fresh GPU containers in each of two runs. Each container ran a complete small BT.709 AV1 decode, scale and encode while the host accepted members. Detection took 4.78–4.99 seconds and finished before the first rendition request. Across the four browser sessions, the first 320×180 rendition was ready in 5.22–5.76 seconds from the request. Earlier runs on the same bench waited 9.15 seconds with on-demand detection. A request made immediately after starting the host can still wait for detection. FFmpeg startup and waiting for a usable source keyframe still contribute to the request time.

In the final run, the harness observed a 320×180 presentation callback 5.91 seconds after requesting the rendition in Chrome and 5.92 seconds in Edge. This includes setting up the viewer. From WebRTC signaling for the ready rendition to the first presented frame, the browsers measured 463 and 467 ms respectively. The 30 fps prerecorded source has a one-second keyframe interval. These browser timings and the native 4K/120 decoder-input timings measure different intervals. The browser logs are `results/cold-verified-browsers.log` and `results/cold-release-browsers.log`.
