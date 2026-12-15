# Windows native stream playback

The Windows app can receive video through the Rust Noise playback client and draw the result in a Direct3D child window. WebView2 owns the tile, its controls, voice and game audio. Video pixels stay on the GPU. Each Watch identifies the exact track and publication generation and has its own helper process.

## Requirements and behavior

Ship the Windows app and its matching `noise-probe.exe` together, and update the host's bundled web client. A browser or older shell without the bridge continues using WebRTC. The Windows setting **Use NVIDIA hardware playback for new streams when available** defaults to on. It applies on the next Watch and is independent of capture and encoding.

The helper checks the presentation adapter and tries to create an NVDEC decoder per codec for H.264, HEVC, AV1, VP8 and VP9. The host can consider the result when choosing Auto for a new share. AV1 remains preferred when appropriate. HEVC still requires compatible viewers. A successful basic probe cannot guarantee support for every profile, resolution or HDR output. Active shares keep their selected codec.

A failed native start or repeated visible presentation failure offers the stream to WebRTC once. A browser without a compatible decoder can still show an unsupported-codec notice. Static pictures and hidden windows do not require a constant presentation rate. Browser picture-in-picture requires a browser video track. To use it, turn off native playback and reopen the stream.

The desktop verifies the host document, resolves the relay and creates the playback panel. The page cannot supply a destination address or window handle. The helper receives the session over a private pipe. The host determines the viewer transport from the admitted watch. When diagnostics are enabled, decode and presentation rates are separate. A successful DXGI present does not measure physical display latency.

## Reproducing the checks

Use a Windows machine with a supported NVIDIA adapter, WebView2 and ffmpeg with the software encoders in the product fixture. These tests use generated pictures, test accounts and local hosts. Run the timed checks separately. The HD check exercises a 1080p to 1440p stream transition in a smaller hidden panel. Its short, repeating input measures decode and presentation throughput, not perceptual quality or behavior on the public internet.

```powershell
$features = 'native-nvidia,windows-capture,windows-audio,opus-audio,windows-desktop'
cargo build --locked --features $features --bin Noise --bin noise-probe
cargo test --locked --features $features --bin noise-probe
cargo test --locked --features $features --test rtc web_rtp_publishers
$env:NOISE_TEST_WATCH_HD = '1'
cargo test --locked --features $features --test product -- --ignored --exact native_watch::embedded_native_watch_matrix --nocapture
Remove-Item Env:NOISE_TEST_WATCH_HD
node --test --test-concurrency=1 scripts/test-auto-codecs.mjs scripts/test-stream-quality.mjs scripts/test-rc10-streaming.mjs scripts/test-rc9-browser.mjs scripts/test-desktop-sheet.mjs
```

For the H.264 WebView2 smoke test, run the library test binary beside the matching helper in a new, disposable directory. This exercises the real Watch method and bridge with a synthetic room in a hidden window. It does not cover physical mouse interaction, HDR displays or cross-adapter behavior.

```powershell
$build = cargo test --locked --features $features --lib --no-run --message-format=json
$binary = $build | ForEach-Object { $_ | ConvertFrom-Json } |
  Where-Object { $_.executable -and $_.target.name -eq 'noise_relay' -and $_.profile.test } |
  Select-Object -ExpandProperty executable -First 1
$testRoot = New-Item -ItemType Directory -Path (Join-Path $env:TEMP ([guid]::NewGuid().ToString()))
Copy-Item -LiteralPath $binary -Destination "$testRoot/test.exe"
Copy-Item -LiteralPath target/debug/noise-probe.exe -Destination $testRoot
$oldLocal = $env:LOCALAPPDATA
try {
  $env:LOCALAPPDATA = $testRoot.FullName
  & "$testRoot/test.exe" --ignored --exact desktop::native_watch::fixture::embedded_webview_watch --nocapture
} finally {
  $env:LOCALAPPDATA = $oldLocal
}
```
