#Requires -Version 7.4
# From the repo root, in a fresh pwsh process. Requires a local release
# server and codec probe (see docs/rc9-verification.md), FFmpeg with libaom,
# libx264 or libx265 (according to -Codec) and ffprobe for H.26x,
# Node and Edge. No VM, real media, production profile or public endpoints.
# Example: pwsh -NoProfile -File scripts/test-three-share-replay.ps1 -Label dual -Limited 2
# -LimitCycles 5 repeats a 20 s cap and 24 s recovery on the same peers.
# The exit code includes the conservative per-tick callback deadline test.
param(
  [Parameter(Mandatory)][ValidatePattern('^[a-zA-Z0-9_-]+$')][string]$Label,
  [ValidateRange(0,2)][int]$Limited = 0,
  [ValidateRange(0,500)][int]$BurstMs = 0,
  [ValidateRange(0,100)][int]$WatchLegMs = 0,
  [ValidateRange(6,90)][int]$Rounds = 6,
  [ValidateSet(10,20)][int]$GamePacketMs = 10,
  [ValidateRange(10,30)][int]$LimitRounds = 10,
  [ValidateRange(1,15)][int]$LimitCycles = 1,
  [string]$BinDir = 'target/rc9-vm/release',
  [ValidateSet('edge','chrome')][string]$Browser = 'edge',
  [ValidateRange(0,1000000)][int]$BudgetKbps = 0,
  [switch]$Voice, [switch]$Manual, [switch]$Mixed, [switch]$ReleaseBudget, [switch]$HitKeyframe,
  [switch]$TraceDecoded, [switch]$WithRtx, [switch]$GameAudio, [switch]$Nvenc, [switch]$AudioJitter,
  [ValidateSet('restart','continuous')][string]$H264Sizing,
  [ValidateSet('av1','h264','h265')][string]$Codec = 'av1'
)
$ErrorActionPreference = 'Stop'
if ($H264Sizing -and ($Nvenc -or $Codec -ne 'h264')) { throw 'Synthetic sizing requires pre-encoded H.264' }
$env:NOISE_TEST_H264_SIZING = "$H264Sizing".ToLowerInvariant()
if ($GameAudio -and !$Voice) { throw 'Use -GameAudio with -Voice' }
if ($AudioJitter -and !$GameAudio) { throw 'Use -AudioJitter with -GameAudio' }
if ($GamePacketMs -ne 10 -and !$GameAudio) { throw 'Use -GamePacketMs with -GameAudio' }
$Codec = $Codec.ToLowerInvariant()
if ($TraceDecoded -and $ReleaseBudget) { throw 'Decode tracing requires continuous replay' }
if ($ReleaseBudget -and ($Limited -or $Mixed -or $Manual)) { throw 'Budget release requires six unimpaired Auto watches' }
if ($Mixed -and ($Manual -or $Limited)) { throw 'Mixed requires six unimpaired Auto watches' }
if ($HitKeyframe -and $BurstMs -ne 100) { throw 'Keyframe alignment needs -BurstMs 100' }
if ($BurstMs -and !$Limited) { throw 'Select one or two downlinks for the burst' }
if ($WatchLegMs -and !$Limited) { throw 'Select one or two impaired watches for the delay' }
if ($LimitRounds -ne 10 -and (!$Limited -or $BurstMs)) { throw 'Extra limited rounds require a sustained cap' }
$maxRounds = if ($Nvenc) { 131 } else { 341 }
if ($LimitCycles -gt 1 -and (!$Limited -or $BurstMs -or $Rounds + $LimitCycles * ($LimitRounds + 12) -gt $maxRounds)) {
    throw "Repeated caps require sustained impairment and at most $maxRounds total rounds"
}
$bin = $BinDir
foreach ($name in 'noise-server.exe', 'noise-codec-probe.exe') {
    if (!(Test-Path -LiteralPath "$bin/$name" -PathType Leaf)) { throw "Build $bin/$name first" }
}
$root = 'results/three-share-replay'
$base = "$root/$Label"
if ((Test-Path "$base.json") -or (Test-Path "$base.log")) { throw 'Use a new label' }
$dir = "$root/synthetic-$Codec"
New-Item -ItemType Directory -Force -Path $dir | Out-Null
foreach ($kb in @(12000,10500,9000,7500,6600,6000,5400,4800,4200,3600,3000,2400,1800,1200,800,500,250)) {
    if ($Nvenc) { break }
    if ($Codec -ne 'av1') {
        # A closed one-second Annex B GOP. Keep AUDs to mark frame boundaries,
        # repeated parameter sets for late joins and no reordered B pictures.
        $name = "$dir/$kb.$Codec"
        if (Test-Path $name) { continue }
        $params = 'aud=1:repeat-headers=1:scenecut=0:bframes=0:keyint=60'
        $argsVideo = if ($Codec -eq 'h264') {
            @('-c:v','libx264','-preset','veryfast','-tune','zerolatency','-threads','3',
              '-x264-params',"${params}:sliced-threads=0:nal-hrd=cbr",'-f','h264')
        } else {
            @('-c:v','libx265','-preset','ultrafast','-tune','zerolatency',
              '-x265-params',"${params}:pools=3:frame-threads=1:log-level=error:strict-cbr=1",'-f','hevc')
        }
        ffmpeg -loglevel error -nostdin -y -f lavfi -i "testsrc2=size=2560x1440:rate=60" -frames:v 60 -pix_fmt yuv420p -b:v "${kb}k" -minrate "${kb}k" -maxrate "${kb}k" -bufsize "$([int]($kb/4))k" @argsVideo "$name.partial"
        if ($LASTEXITCODE) { throw "Synthetic $Codec generation failed" }
        $format = if ($Codec -eq 'h265') { 'hevc' } else { 'h264' }
        # Raw H.264 can advertise the 120 Hz field clock as r_frame_rate.
        # Check actual picture durations and count instead.
        $check = ffprobe -loglevel error -f $format -show_entries stream=width,height:packet=duration_time,flags -of json "$name.partial" | ConvertFrom-Json
        $s = $check.streams[0]
        if ($LASTEXITCODE -or $s.width -ne 2560 -or $s.height -ne 1440 -or $check.packets.Count -ne 60 -or
            @($check.packets | Where-Object { [Math]::Abs([double]$_.duration_time - 1/60) -gt 0.000001 }).Count -or
            $check.packets[0].flags -notmatch 'K' -or @($check.packets | Where-Object flags -Match 'K').Count -ne 1) {
            throw "Unexpected synthetic $Codec geometry, cadence or packet count"
        }
        Move-Item -LiteralPath "$name.partial" -Destination $name
        continue
    }
    $name = "$dir/$kb.ivf"
    if (Test-Path $name) { continue }
    ffmpeg -loglevel error -nostdin -y -f lavfi -i "testsrc2=size=2560x1440:rate=60" -frames:v 60 -c:v libaom-av1 -usage realtime -cpu-used 8 -threads 12 -row-mt 1 -tiles 4x2 -lag-in-frames 0 -g 60 -b:v "${kb}k" -minrate "${kb}k" -maxrate "${kb}k" -bufsize "$([int]($kb/4))k" -f ivf "$name.partial"
    if ($LASTEXITCODE) { throw 'Synthetic AV1 generation failed' }
    Move-Item -LiteralPath "$name.partial" -Destination $name
}
$flags = 'native-nvidia,windows-capture,windows-audio,opus-audio,windows-desktop'
if ($GameAudio) { $flags += ',replay-timing' }
$meta = cargo test --locked --bin noise-codec-probe --features $flags --no-run --message-format=json 2>"$base-build.log"
if ($LASTEXITCODE) {
    # Cargo sends rendered compiler errors on stdout in JSON mode.
    $meta | ConvertFrom-Json | Where-Object { $_.reason -eq 'compiler-message' } |
        ForEach-Object { $_.message.rendered } | Add-Content -LiteralPath "$base-build.log"
    throw "Probe test build failed, see $base-build.log"
}
$test = ($meta | ConvertFrom-Json | Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'noise-codec-probe' -and $_.executable }).executable
if (!$test) { throw 'Cannot locate the replay binary' }
$env:NOISE_TEST_AUDIO_JITTER = [string][int]$AudioJitter.IsPresent
if ($AudioJitter) { $env:NOISE_TEST_TRACE_AUDIO_ROUNDS = '1' }
foreach ($binary in @($test,"$bin/noise-server.exe","$bin/noise-codec-probe.exe")) {
    $item = Get-FileHash -LiteralPath $binary -Algorithm SHA256
    Add-Content -LiteralPath "$base-build.log" -Value ("{0} {1}" -f (Split-Path -Leaf $binary), $item.Hash)
}
$env:NOISE_TEST_NVENC_SCENE = $null
$env:NOISE_TEST_REPLAY_PUBLISHER = $test
$env:NOISE_TEST_AV1_REPLAY = (Resolve-Path $dir).Path
$env:NOISE_TEST_REPLAY_NVENC = [string][int]$Nvenc.IsPresent
$env:NOISE_TEST_REPLAY_CODEC = $Codec.ToLowerInvariant()
$env:NOISE_TEST_DIRECT_WATCHER = if ($Mixed) { $test } else { $null }
$env:NOISE_TEST_SELECTED_PUBLISHER = $null
$env:NOISE_TEST_TRACE_PIXELS = '0'
$env:NOISE_TEST_DECODE_TRACE = [string][int]$TraceDecoded.IsPresent
$env:NOISE_TEST_WATCH_RTX = [string][int]$WithRtx.IsPresent
$env:NOISE_TEST_VIDEO_DELAY_MS = 'adaptive'
$env:NOISE_NATIVE_TRANSPORT = 'tcp'
$env:NOISE_TEST_LIMIT_WATCHES = "$Limited"
$env:NOISE_TEST_VOICE = [string][int]$Voice.IsPresent
$env:NOISE_TEST_GAME_AUDIO = [string][int]$GameAudio.IsPresent
$env:NOISE_TEST_GAME_PACKET_MS = [string]$GamePacketMs
$env:NOISE_TEST_MANUAL = [string][int]$Manual.IsPresent
$env:NOISE_TEST_RELEASE_BUDGET = [string][int]$ReleaseBudget.IsPresent
$env:NOISE_TEST_BURST_MS = "$BurstMs"
$env:NOISE_TEST_WATCH_LEG_MS = "$WatchLegMs"
$env:NOISE_TEST_HIT_KEYFRAME = [string][int]$HitKeyframe.IsPresent
$env:NOISE_TEST_WATCH_ROUNDS = "$Rounds"
$env:NOISE_TEST_LIMIT_ROUNDS = "$LimitRounds"
$env:NOISE_TEST_LIMIT_CYCLES = "$LimitCycles"
$opts = @()
if ($ReleaseBudget) { $BudgetKbps = 45000 }
if ($BudgetKbps) { $opts += @('--video-budget-kbps', $BudgetKbps) }
node scripts/test-browser-media.mjs --server-bin "$bin/noise-server.exe" --codec-probe-bin "$bin/noise-codec-probe.exe" --browser $Browser.ToLowerInvariant() --three-shares --json @opts > "$base.json" 2> "$base.log"
exit $LASTEXITCODE
