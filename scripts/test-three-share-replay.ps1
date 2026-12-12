#Requires -Version 7.4
# From the repo root, in a fresh pwsh process. Requires a local release
# server and codec probe (see docs/rc9-verification.md), FFmpeg with libaom,
# Node and Edge. No VM, real media, production profile or public endpoints.
# Example: pwsh -NoProfile -File scripts/test-three-share-replay.ps1 -Label dual -Limited 2
# The exit code includes the conservative per-tick callback deadline test.
param(
  [Parameter(Mandatory)][ValidatePattern('^[a-zA-Z0-9_-]+$')][string]$Label,
  [ValidateRange(0,2)][int]$Limited = 0,
  [ValidateRange(0,500)][int]$BurstMs = 0,
  [ValidateRange(0,100)][int]$WatchLegMs = 0,
  [ValidateRange(6,90)][int]$Rounds = 6,
  [ValidateRange(10,30)][int]$LimitRounds = 10,
  [string]$BinDir = 'target/rc9-vm/release',
  [ValidateRange(0,1000000)][int]$BudgetKbps = 0,
  [switch]$Voice, [switch]$Manual, [switch]$Mixed, [switch]$ReleaseBudget, [switch]$HitKeyframe,
  [switch]$TraceDecoded, [switch]$WithRtx
)
$ErrorActionPreference = 'Stop'
if ($TraceDecoded -and $ReleaseBudget) { throw 'Decode tracing requires continuous replay' }
if ($ReleaseBudget -and ($Limited -or $Mixed -or $Manual)) { throw 'Budget release requires six unimpaired Auto watches' }
if ($Mixed -and ($Manual -or $Limited)) { throw 'Mixed requires six unimpaired Auto watches' }
if ($HitKeyframe -and $BurstMs -ne 100) { throw 'Keyframe alignment needs -BurstMs 100' }
if ($BurstMs -and !$Limited) { throw 'Select one or two downlinks for the burst' }
if ($WatchLegMs -and !$Limited) { throw 'Select one or two impaired watches for the delay' }
if ($LimitRounds -ne 10 -and (!$Limited -or $BurstMs)) { throw 'Extra limited rounds require a sustained cap' }
$bin = $BinDir
foreach ($name in 'noise-server.exe', 'noise-codec-probe.exe') {
    if (!(Test-Path -LiteralPath "$bin/$name" -PathType Leaf)) { throw "Build $bin/$name first" }
}
$root = 'results/three-share-replay'
$base = "$root/$Label"
if ((Test-Path "$base.json") -or (Test-Path "$base.log")) { throw 'Use a new label' }
$dir = "$root/synthetic-av1"
New-Item -ItemType Directory -Force -Path $dir | Out-Null
foreach ($kb in @(12000,10500,9000,7500,6600,6000,5400,4800,4200,3600,3000,2400,1800,1200,800,500,250)) {
    $name = "$dir/$kb.ivf"
    if (Test-Path $name) { continue }
    ffmpeg -loglevel error -nostdin -y -f lavfi -i "testsrc2=size=2560x1440:rate=60" -frames:v 60 -c:v libaom-av1 -usage realtime -cpu-used 8 -threads 12 -row-mt 1 -tiles 4x2 -lag-in-frames 0 -g 60 -b:v "${kb}k" -minrate "${kb}k" -maxrate "${kb}k" -bufsize "$([int]($kb/4))k" -f ivf "$name.partial"
    if ($LASTEXITCODE) { throw 'Synthetic AV1 generation failed' }
    Move-Item -LiteralPath "$name.partial" -Destination $name
}
$flags = 'native-nvidia,windows-capture,windows-audio,opus-audio,windows-desktop'
$meta = cargo test --locked --bin noise-codec-probe --features $flags --no-run --message-format=json 2>"$base-build.log"
if ($LASTEXITCODE) {
    # Cargo sends rendered compiler errors on stdout in JSON mode.
    $meta | ConvertFrom-Json | Where-Object { $_.reason -eq 'compiler-message' } |
        ForEach-Object { $_.message.rendered } | Add-Content -LiteralPath "$base-build.log"
    throw "Probe test build failed, see $base-build.log"
}
$test = ($meta | ConvertFrom-Json | Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'noise-codec-probe' -and $_.executable }).executable
if (!$test) { throw 'Cannot locate the replay binary' }
$env:NOISE_TEST_NVENC_SCENE = $null
$env:NOISE_TEST_REPLAY_PUBLISHER = $test
$env:NOISE_TEST_AV1_REPLAY = (Resolve-Path $dir).Path
$env:NOISE_TEST_DIRECT_WATCHER = if ($Mixed) { $test } else { $null }
$env:NOISE_TEST_SELECTED_PUBLISHER = $null
$env:NOISE_TEST_TRACE_PIXELS = '0'
$env:NOISE_TEST_DECODE_TRACE = [string][int]$TraceDecoded.IsPresent
$env:NOISE_TEST_WATCH_RTX = [string][int]$WithRtx.IsPresent
$env:NOISE_TEST_VIDEO_DELAY_MS = 'adaptive'
$env:NOISE_NATIVE_TRANSPORT = 'tcp'
$env:NOISE_TEST_LIMIT_WATCHES = "$Limited"
$env:NOISE_TEST_VOICE = [string][int]$Voice.IsPresent
$env:NOISE_TEST_MANUAL = [string][int]$Manual.IsPresent
$env:NOISE_TEST_RELEASE_BUDGET = [string][int]$ReleaseBudget.IsPresent
$env:NOISE_TEST_BURST_MS = "$BurstMs"
$env:NOISE_TEST_WATCH_LEG_MS = "$WatchLegMs"
$env:NOISE_TEST_HIT_KEYFRAME = [string][int]$HitKeyframe.IsPresent
$env:NOISE_TEST_WATCH_ROUNDS = "$Rounds"
$env:NOISE_TEST_LIMIT_ROUNDS = "$LimitRounds"
$opts = @()
if ($ReleaseBudget) { $BudgetKbps = 45000 }
if ($BudgetKbps) { $opts += @('--video-budget-kbps', $BudgetKbps) }
node scripts/test-browser-media.mjs --server-bin "$bin/noise-server.exe" --codec-probe-bin "$bin/noise-codec-probe.exe" --browser edge --three-shares --json @opts > "$base.json" 2> "$base.log"
exit $LASTEXITCODE
