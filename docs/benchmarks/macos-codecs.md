# Mac sharing benchmarks

On 23 December 2026 we tested two 16 GB M4 Macs on AC power with Low Power Mode off. The Mac mini ran macOS 27.2 and the MacBook Air ran macOS 27.2.1. These are measurements of the encoder and the Noise capture queue. Network delay, screen capture, game performance and viewer rendering are outside the timed interval.

## Reproduce

From the repository root on Apple Silicon, run

```sh
(cd desktop/macos && NOISE_CODEC_BENCH=1 swift test -c release --filter CodecBenchmarkTests)
python3 scripts/browser/mac-av1.py --require-av1 --rtc
cargo test --locked --features opus-audio --bin noise-mac-publish
cargo test --locked --lib --features opus-audio videotoolbox_hevc
```

The first command requires working hardware encoders for both codecs. The second requires hardware AV1 decoding and WebKit send and receive support for both local loopbacks. It uses synthetic canvas frames on loopback. Older Apple Silicon may lack AV1 hardware, which does not prevent H.264 and HEVC sharing.

## Method

The release test generates 30 NV12 pictures with a scrolling textured scene, moving shapes and small stationary text. It repeats them at 60 Hz with one second of warm-up and six seconds of measurement for each codec, H.264 first. Input targets are 12, 15 and 30 Mbps respectively. Both use SDR. The benchmark uses the same sleep policy and single pending picture as a share. A late picture may be replaced. The test pairs original presentation timestamps with encoded access units, excludes retries from matched frame counts and decodes the packets offline. A successful test checks preflight, hardware use, valid output and decoding. It does not certify sustained frame rate.

- Frames count matched original inputs out of 360 scheduled. The final drain lets the last packet arrive. A retry can deliver an image under a new timestamp.
- p95 includes waiting for the encoder after handing the picture to Noise. Gap is the longest interval between encoded packets. Both are in milliseconds.
- Higher luma PSNR means lower squared pixel error for the frames both codecs delivered. It does not score missing frames, colour fidelity or subjective quality.
- CPU is process time as a percentage of one core. Hardware media engines and work performed by other processes are outside this metric.

## Results

[Raw run data](macos-codecs.json) includes previous runs and the initial dedicated low-latency HEVC trial for comparison. Compare PSNR within a pair because drops can change the set of common frames.

| Mac | Size | Codec | Frames | p95 ms | Gap ms | Mbps | PSNR dB | CPU |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| mini | 1080p | H.264 | 360 | 8.36 | 25.38 | 11.83 | 40.36 | 5.98% |
| mini | 1080p | HEVC | 360 | 7.82 | 24.28 | 11.96 | 40.55 | 5.63% |
| mini | 1440p | H.264 | 360 | 9.62 | 24.94 | 14.70 | 36.72 | 2.85% |
| mini | 1440p | HEVC | 360 | 10.09 | 24.99 | 14.94 | 37.76 | 2.84% |
| mini | 2160p | H.264 | 332 | 34.20 | 23.19 | 29.13 | 39.66 | 2.71% |
| mini | 2160p | HEVC | 360 | 18.24 | 27.46 | 29.98 | 36.56 | 2.53% |
| Air | 1080p | H.264 | 360 | 6.09 | 25.09 | 11.84 | 40.36 | 3.27% |
| Air | 1080p | HEVC | 360 | 6.41 | 24.88 | 11.97 | 40.55 | 3.27% |
| Air | 1440p | H.264 | 360 | 8.12 | 25.04 | 14.70 | 36.72 | 1.56% |
| Air | 1440p | HEVC | 360 | 8.83 | 25.01 | 14.94 | 37.76 | 1.74% |
| Air | 2160p | H.264 | 360 | 25.46 | 18.98 | 29.92 | 39.23 | 1.72% |
| Air | 2160p | HEVC | 360 | 9.96 | 25.04 | 29.98 | 36.55 | 1.60% |

## Choosing a codec

At 1080p60 H.264 had lower median latency on both Macs, with a small difference in luma PSNR. The mini's p95 slightly favoured HEVC on the final run. At 1440p60 HEVC improved luma PSNR by about 1 dB at a similar bitrate, with both encoders keeping up. This makes 1440p60 a good starting point for detail and motion.

At 4K60, Apple's dedicated low-latency HEVC mode matched just 299 of 360 scheduled frames on the mini and 337 on the Air in the first trial. The ordinary real-time HEVC mode with frame reordering disabled kept more of the motion, at the cost of higher pixel error on frames delivered by both codecs. In the final run HEVC scored 3.1 dB below H.264 on the mini and 2.7 dB below it on the Air. Auto favours cadence here. The H.264 preference remains available.

The table reports the final run. Thermal state stayed nominal on the mini and fair on the Air. Neither Mac triggered the new first-frame timeout during these successful runs. The two previous runs used the same power assertion and encoder settings while we refined recovery on encoder failure. Both matched all 360 HEVC frames at 4K on both Macs, but the mini's p95 changed from 17.02 to 27.94 ms. An earlier run without the app's power assertion matched 356 on the mini at 41.34 ms p95. These runs do not establish that the power assertion caused that difference. They also cannot predict sustained 4K60 under game load. See `previousRuns`, `withoutPowerAssertion` and `initialLowLatencyTrial` in the raw data.

Auto tries HEVC above 1080p through 60 fps only with a nonempty, complete set of hardware HEVC reports from the other voice participants and a successful hardware probe. It starts with H.264 when those checks fail. The codec is fixed until sharing stops. A later viewer or someone outside voice may need the sender to restart with H.264.

## Receiver checks

On both Macs, VideoToolbox reported hardware AV1 and HEVC decode support. The local WebKit checks recovered red and blue pixels from the decoded AV1 and HEVC WebRTC receiver tracks at 640 × 360. A separate WebCodecs AV1 test also decoded both colours with hardware preferred. The hidden video element did not present frames, so these checks establish track decoding only. They do not establish which decoder WebKit chose for a live call or verify visible playback from a Windows sender through the relay.

A separate Rust test parses a synthetic 1280 × 720 HEVC keyframe produced by VideoToolbox on the mini. The publisher integration tests exercise the local relay with synthetic media. No screen contents, microphone or user accounts were used. M1 through M3 hardware remains untested.
