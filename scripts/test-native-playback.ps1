# Two real member publications and an independently authenticated native viewer.
param(
    [string]$ContainerImage = 'noise-relay:calibration',
    [ValidateRange(320,3840)][int]$Width = 3840,
    [ValidateRange(240,2160)][int]$Height = 2160,
    [ValidateRange(15,120)][int]$Fps = 120,
    [ValidateRange(1,100)][int]$Mbps = 25,
    [ValidateRange(2,60)][int]$Seconds = 6,
    [switch]$NoBuild,
    [switch]$ShapeLink,
    # Emulated netem round-trip delay split evenly across ingress and egress container legs.
    [ValidateRange(0,1000)][int]$ShapeRttMs = 20,
    [switch]$PerMemberLink,
    [switch]$MixedHdr,
    [ValidateSet("None","Sdr","Both")][string]$MixedPresentation = "None",
    [switch]$AssertDeadlines,
    # Archive each watched decoder input privately and decode it offline at
    # full picture size after both timed samples. Off by default.
    [switch]$VerifyOffline,
    # Run concurrent two-way Opus voice between sender A and the viewer on SDR runs.
    # MixedHdr already includes duplex Opus voice.
    [switch]$OpusVoice,
    # Capture only the numbered windows created by the two publisher processes.
    [switch]$WindowCapture,
    # Matched control with one publisher and the right viewer tile idle.
    [switch]$SingleSource,
    [switch]$AllocationStep,
    [switch]$SampleQuality,
    [switch]$UplinkStep,
    [switch]$AutoUplink,
    [switch]$SerialSetup,
    [ValidateSet('DualFirst','SingleFirst')][string]$AutoJoinOrder,
    [ValidateRange(50000,75000)][int]$AllocationPayloadKbps = 67500,
    [switch]$PresentTiles,
    # Independently observe checked pixel IDs from the viewer's own generated window.
    [switch]$ObserveTiles,
    [ValidateRange(0,4)][int]$PairWindowMs = 0,
    [ValidateRange(0,16)][int]$PaceBufferMs = 0,
    [switch]$VariableCadence,
    [ValidateRange(0,60000)][int]$SourceHoldAtMs = 0,
    [ValidateRange(0,10000)][int]$SourceHoldMs = 0,
    [ValidateRange(0,1000)][int]$ViewerStallMs = 0,
    [switch]$GameAudio,
    [switch]$SourceGameAudio,
    # Keep the six numeric clock/ID ledgers for independent analysis.
    [string]$CaptureTrace,
    # Sample viewer/publisher CPU and device-wide NVIDIA engine counters during Watch.
    [switch]$Resources,
    # Optional snapshot directory containing noise-probe.exe and noise-codec-probe.exe.
    [Alias('SnapshotDir','BinDir')][string]$ProbeDir,
    [string]$ProbeBin,
    [string]$CodecProbeBin
)
$ErrorActionPreference = 'Stop'
$playbackScriptHash = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash
$allocationTrial = $AllocationStep -or $AutoJoinOrder
if ($SampleQuality -and !$AutoJoinOrder) { throw '-SampleQuality requires a two-viewer Auto allocation trial.' }
if ($UplinkStep) {
    if ($allocationTrial -or $SingleSource -or $MixedHdr -or $VariableCadence) { throw 'The sender uplink step uses two fixed SDR sources and one viewer.' }
    if (!$PSBoundParameters.ContainsKey('Mbps')) { $Mbps=50 }
    if (!$PSBoundParameters.ContainsKey('Seconds')) { $Seconds=60 }
    if ($Mbps -ne 50 -or $Seconds -lt 45) { throw 'The sender uplink step requires 50 Mbps and at least 45 seconds.' }
    $WindowCapture = $ObserveTiles = $PerMemberLink = $OpusVoice = $true
    . (Join-Path $PSScriptRoot 'native-allocation.ps1')
    . (Join-Path $PSScriptRoot 'native-uplink-step.ps1')
}
if ($AutoJoinOrder -and ($AllocationStep -or $SingleSource -or $GameAudio -or $SourceGameAudio)) { throw 'Auto allocation uses two sources and a duplex voice pair for each viewer.' }
if ($allocationTrial) {
    if (!$PSBoundParameters.ContainsKey('Mbps')) { $Mbps = 50 }
    if (!$PSBoundParameters.ContainsKey('Seconds')) { $Seconds = 45 }
    if ($Mbps -ne 50 -or $Seconds -lt 35 -or $MixedHdr -or $VariableCadence) { throw 'The allocation scenario uses 50 Mbps, fixed SDR, and a Watch of at least 35 seconds.' }
    $SingleSource = [bool]$AllocationStep
    $WindowCapture = $PerMemberLink = $OpusVoice = $true
    if ($AutoJoinOrder) { $ObserveTiles = $true }
    $helper = Join-Path $PSScriptRoot 'native-allocation.ps1'
    $allocationHarnessHash = (Get-FileHash -LiteralPath $helper -Algorithm SHA256).Hash
    if ($SampleQuality) { $qualityScorerHash = (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot 'score-capture-quality.py')).Hash }
    . $helper
} elseif ($PSBoundParameters.ContainsKey('AllocationPayloadKbps')) {
    throw '-AllocationPayloadKbps requires an allocation trial.'
}
if ($PerMemberLink -and $ShapeLink) { throw 'Select a shared link or independent per-member links.' }
if ($PSBoundParameters.ContainsKey('ShapeRttMs') -and !$ShapeLink) { throw '-ShapeRttMs requires -ShapeLink.' }
if ($ShapeRttMs % 2 -ne 0) { throw '-ShapeRttMs must be an even integer so ingress and egress legs get equal whole-millisecond delay.' }
if ($PerMemberLink) {
    $linkScript = Join-Path $PSScriptRoot 'native-link.ps1'
    $linkScriptHash = (Get-FileHash -LiteralPath $linkScript -Algorithm SHA256).Hash
    . $linkScript
}
if ($MixedPresentation -ne "None" -and !$MixedHdr) { throw "-MixedPresentation requires -MixedHdr." }
if ($MixedHdr -and $VerifyOffline) { throw 'Use -VerifyOffline with the two-track SDR sample.' }
if ($MixedHdr -and $WindowCapture) { throw 'The generated capture windows use SDR.' }
if ($CaptureTrace -and !$WindowCapture) { throw '-CaptureTrace requires -WindowCapture.' }
if ($Resources -and !$WindowCapture) { throw '-Resources requires -WindowCapture.' }
if ($ObserveTiles) { $PresentTiles = $true }
if ($PresentTiles -and $Fps -eq 120 -and !$PairWindowMs -and !$PSBoundParameters.ContainsKey('PaceBufferMs')) {
    $PaceBufferMs = 6
}
if ($PairWindowMs -and !$PresentTiles) { throw '-PairWindowMs requires tile presentation.' }
if ($PaceBufferMs -and (!$PresentTiles -or $PairWindowMs)) { throw 'Use -PaceBufferMs with tile presentation and immediate pairing.' }
if ($VariableCadence -and (!$WindowCapture -or $Fps -ne 120)) { throw '-VariableCadence requires generated window capture and 120 output slots per second.' }
if (($SourceHoldMs -or $SourceHoldAtMs) -and (!$VariableCadence -or !$SourceHoldAtMs -or $SourceHoldMs -le 250)) { throw 'A deliberate source hold requires variable cadence, a start offset and a duration over 250 ms.' }
if ($ViewerStallMs -and (!$VariableCadence -or $Seconds -lt 4)) { throw 'A diagnostic viewer stall requires variable cadence and a sample of at least four seconds.' }
if ($PresentTiles -and !$WindowCapture) { throw '-PresentTiles requires the generated window capture sources for source-to-viewer scoring.' }
if ($SourceGameAudio) {
    if (!$WindowCapture) { throw '-SourceGameAudio requires -WindowCapture.' }
    $GameAudio = $true
}
if ($MixedHdr -and $GameAudio) { throw 'Use -GameAudio with the two SDR sources.' }
if ($GameAudio) { $OpusVoice = $true }
if ($SingleSource -and (!$WindowCapture -or $GameAudio -or $PairWindowMs)) {
    throw '-SingleSource requires -WindowCapture. Game-audio switching and tile pairing require two sources.'
}
$videoTracks = @(21)
if (!$SingleSource) { $videoTracks += 22 }
$publishedTracks = $videoTracks
$sourceCount = $publishedTracks.Count
if ($AutoJoinOrder -eq 'SingleFirst') { $videoTracks = @(21) }
if ($CaptureTrace -and (Test-Path -LiteralPath $CaptureTrace)) { throw "Capture trace already exists at $CaptureTrace" }
$viewerCount = if ($MixedHdr) { 2 } else { 1 }
$linkViewers = if ($allocationTrial) { 2 } else { $viewerCount }
$budget = if ($allocationTrial) { $AllocationPayloadKbps } else { $Mbps * 1000 * $sourceCount * $viewerCount }
function New-SharedLinkConfig {
    param(
        [ValidateRange(1,100)][int]$Mbps,
        [ValidateRange(1,2)][int]$SourceCount,
        [ValidateRange(1,2)][int]$ViewerCount,
        [ValidateRange(0,1000)][int]$ShapeRttMs = 20,
        [switch]$MixedHdr
    )
    if ($ShapeRttMs % 2 -ne 0) {
        throw '-ShapeRttMs must be an even integer so ingress and egress legs get equal whole-millisecond delay.'
    }
    $delayMsPerLeg = [int]($ShapeRttMs / 2)
    $ingressKbps = $Mbps * 1250 * $SourceCount
    $egressKbps = $ingressKbps * $ViewerCount
    $rules = @(
        'ip link add noise-ifb type ifb',
        'ip link set noise-ifb up',
        'tc qdisc add dev eth0 handle ffff: ingress',
        'tc filter add dev eth0 parent ffff: protocol ip prio 1 u32 match u32 0 0 action mirred egress redirect dev noise-ifb',
        "tc qdisc replace dev eth0 root netem delay ${delayMsPerLeg}ms limit 4096 rate ${egressKbps}kbit",
        "tc qdisc replace dev noise-ifb root netem delay ${delayMsPerLeg}ms limit 4096 rate ${ingressKbps}kbit"
    )
    $report = [ordered]@{
        ingress_kbps = $ingressKbps
        egress_kbps = $egressKbps
        delay_ms_per_leg = $delayMsPerLeg
        emulated_round_trip_delay_ms = $ShapeRttMs
    }
    if (!$MixedHdr) { $report.per_direction_kbps = $ingressKbps }
    [pscustomobject]@{
        ingress_kbps = $ingressKbps
        egress_kbps = $egressKbps
        delay_ms_per_leg = $delayMsPerLeg
        emulated_round_trip_delay_ms = $ShapeRttMs
        rules = $rules
        report = $report
    }
}
$sharedLink = if ($ShapeLink) {
    New-SharedLinkConfig -Mbps $Mbps -SourceCount $sourceCount -ViewerCount $viewerCount -ShapeRttMs $ShapeRttMs -MixedHdr:$MixedHdr
}
$linkPlan = if ($PerMemberLink) {
    if ($allocationTrial) { New-NativeLinkPlan -Sources $sourceCount -Viewers 2 -SourceUpKbps 125000 -SourceDownKbps 62500 -ViewerDownKbps 75000 -ServerUploadKbps 75000 }
    else { New-NativeLinkPlan -Sources $sourceCount -Viewers $linkViewers -SourceUpKbps ($Mbps * 1250) }
}
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$defaultBinDir = Join-Path $repo 'target/release'
function ResolveExplicitPath([string]$path, [string]$label, [switch]$Directory) {
    $pathType = if ($Directory) { 'Container' } else { 'Leaf' }
    if (!(Test-Path -LiteralPath $path -PathType $pathType)) {
        throw "$label not found at $path"
    }
    (Resolve-Path -LiteralPath $path).Path
}
$resolvedProbeDir = if ($ProbeDir) { ResolveExplicitPath $ProbeDir 'Probe snapshot directory' -Directory } else { $null }
$clientExplicit = [bool]($ProbeBin -or $resolvedProbeDir)
$codecExplicit = [bool]($CodecProbeBin -or $resolvedProbeDir)
$sourceClient = if ($ProbeBin) {
    ResolveExplicitPath $ProbeBin 'noise-probe executable'
} elseif ($resolvedProbeDir) {
    ResolveExplicitPath (Join-Path $resolvedProbeDir 'noise-probe.exe') 'noise-probe executable in snapshot directory'
} else {
    Join-Path $defaultBinDir 'noise-probe.exe'
}
$sourceCodec = if ($CodecProbeBin) {
    ResolveExplicitPath $CodecProbeBin 'noise-codec-probe executable'
} elseif ($resolvedProbeDir) {
    ResolveExplicitPath (Join-Path $resolvedProbeDir 'noise-codec-probe.exe') 'noise-codec-probe executable in snapshot directory'
} else {
    Join-Path $defaultBinDir 'noise-codec-probe.exe'
}
$name = 'noise-native-watch-' + [guid]::NewGuid().ToString('N')
$volume = "$name-state"
$tempRoot = (Resolve-Path ([IO.Path]::GetTempPath())).Path.TrimEnd('\','/')
$scratch = $null
$stageDir = $null
$client = $null
$codec = $null
$children = @()
$volumeCreated = $false
$containerStarted = $false
$pushedLocation = $false
$priorMode = $env:NOISE_NATIVE_TRANSPORT
$priorWindowTiming = $env:NOISE_PROBE_WINDOW_TIMING
$priorResourcePids = $env:NOISE_PROBE_RESOURCE_SOURCE_PIDS
$priorClock = $env:NOISE_PROBE_LOCAL_CLOCK_DIR
$cadenceEnv = @{}
foreach ($key in 'NOISE_SOURCE_CADENCE','NOISE_SOURCE_HOLD_AT_MS','NOISE_SOURCE_HOLD_MS','NOISE_PROBE_VARIABLE_CONTENT','NOISE_PROBE_DECODER_STALL_MS','NOISE_PROBE_SAMPLE_QUALITY','NOISE_PROBE_SERIAL_SETUP') {
    $cadenceEnv[$key] = [Environment]::GetEnvironmentVariable($key)
}
$runState = @{
    Failure = $null
    TelemetryErrors = [Collections.Generic.List[string]]::new()
}
function RecordFailure([string]$message) {
    if ($null -eq $runState.Failure) {
        $runState.Failure = $message
    }
}
function StageExecutable([string]$sourcePath, [string]$destDir, [string]$fallbackName, [string]$label) {
    if (!(Test-Path -LiteralPath $sourcePath -PathType Leaf)) {
        throw "$label not found at $sourcePath"
    }
    $resolvedSource = (Resolve-Path -LiteralPath $sourcePath).Path
    $sourceDir = Split-Path -Parent $resolvedSource
    foreach ($dll in @(Get-ChildItem -LiteralPath $sourceDir -Filter '*.dll' -File -ErrorAction SilentlyContinue)) {
        $dstDll = Join-Path $destDir $dll.Name
        if (!(Test-Path -LiteralPath $dstDll -PathType Leaf)) {
            Copy-Item -LiteralPath $dll.FullName -Destination $dstDll -Force
        }
    }
    $leaf = Split-Path -Leaf $resolvedSource
    $dstPath = Join-Path $destDir $leaf
    if (Test-Path -LiteralPath $dstPath -PathType Leaf) {
        $dstPath = Join-Path $destDir $fallbackName
    }
    Copy-Item -LiteralPath $resolvedSource -Destination $dstPath -Force
    [pscustomobject]@{
        Source = $resolvedSource
        Staged = $dstPath
        Sha256 = (Get-FileHash -LiteralPath $dstPath -Algorithm SHA256).Hash
    }
}
function DockerCall {
    $lines = & docker @args
    if ($LASTEXITCODE -ne 0) { throw "Docker failed ($LASTEXITCODE)" }
    $lines
}
function CallMember([string]$file, $request) {
    $message = $request | ConvertTo-Json -Depth 8 -Compress
    for ($attempt=0; $attempt -lt 4; $attempt++) {
        $response = $message | & $client call $file 2>&1
        if ($LASTEXITCODE -eq 0) {
            return (($response -join [Environment]::NewLine) | ConvertFrom-Json)
        }
        $busy = ($response -join ' ') -match '\bserver_busy\b'
        if ($request.area -ne 'presence' -or !$busy -or $attempt -eq 3) {
            $reason = if ($busy) { 'server_busy' } else { "exit $LASTEXITCODE" }
            throw "Native member $($request.area) $($request.command.op) failed ($reason)"
        }
        Start-Sleep -Milliseconds (60 * ($attempt+1))
    }
}
function JoinMember([string]$file, [string]$inviteUrl, [string]$display) {
    $inviteUrl | & $client join $file $display | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Native join failed for $display" }
}
function StartPublisher([string]$file, [int]$track) {
    $info = [Diagnostics.ProcessStartInfo]::new($codec)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $sourceCommand = if ($WindowCapture) { 'share-window' } elseif ($MixedHdr) { 'share-live-hdr' } else { 'share-live' }
    foreach ($arg in @($sourceCommand,$file,'2',"$track","$Width","$Height","$Fps","$($Mbps * 1000)","$($Seconds + 90)")) {
        $info.ArgumentList.Add($arg)
    }
    if ($AutoUplink) { $info.ArgumentList.Add('--auto-uplink') }
    if ($SourceGameAudio) {
        $info.ArgumentList.Add('--game-audio-track')
        $info.ArgumentList.Add([string]($track - 15))
    }
    $process = [Diagnostics.Process]::Start($info)
    @{
        Process = $process
        Out = $process.StandardOutput.ReadToEndAsync()
        Err = $process.StandardError.ReadToEndAsync()
        Track = $track
        Member = $file
    }
}
try {
    Push-Location $repo
    $pushedLocation = $true
    $scratch = (New-Item -ItemType Directory (Join-Path $tempRoot $name)).FullName
    $stageDir = (New-Item -ItemType Directory (Join-Path $scratch 'bin')).FullName
    if (!$NoBuild) {
        $buildBins = @()
        if (!$clientExplicit) { $buildBins += @('--bin','noise-probe') }
        if (!$codecExplicit) { $buildBins += @('--bin','noise-codec-probe') }
        if ($buildBins.Count -gt 0) {
            $features = if ($MixedHdr -or $OpusVoice) { 'native-nvidia,opus-audio' } else { 'native-nvidia' }
            if ($WindowCapture -or $MixedPresentation -ne 'None') { $features += ',windows-capture' }
            cargo build --locked --release --features $features @buildBins
            if ($LASTEXITCODE -ne 0) { throw 'Native probe build failed' }
        }
        if ($ContainerImage -eq 'noise-relay:calibration') {
            DockerCall build --target relay -t $ContainerImage . | Out-Host
        }
        if ($ShapeLink -or $PerMemberLink) { DockerCall build --target shaper -t noise-shaper:calibration . | Out-Host }
    }
    # Stage isolated copies inside this run's scratch dir so Windows never holds
    # image locks on target/release or a snapshot directory during concurrent builds.
    $clientStaged = StageExecutable $sourceClient $stageDir 'noise-probe.exe' 'noise-probe executable'
    $codecStaged = StageExecutable $sourceCodec $stageDir 'noise-codec-probe.exe' 'noise-codec-probe executable'
    $client = $clientStaged.Staged
    $codec = $codecStaged.Staged
    $env:NOISE_NATIVE_TRANSPORT = 'tcp'
    $env:NOISE_PROBE_WINDOW_TIMING = if ($WindowCapture) { '1' } else { $null }
    $env:NOISE_PROBE_LOCAL_CLOCK_DIR = $scratch
    foreach ($key in $cadenceEnv.Keys) { Remove-Item -LiteralPath "Env:$key" -ErrorAction SilentlyContinue }
    $env:NOISE_SOURCE_CADENCE = if ($VariableCadence) { 'variable' } else { 'fixed' }
    if ($SourceHoldMs) {
        $env:NOISE_SOURCE_HOLD_AT_MS = "$SourceHoldAtMs"
        $env:NOISE_SOURCE_HOLD_MS = "$SourceHoldMs"
    }
    if ($SerialSetup) { $env:NOISE_PROBE_SERIAL_SETUP = '1' }
    if ($SampleQuality) { $env:NOISE_PROBE_SAMPLE_QUALITY = '1' }
    if ($VariableCadence) { $env:NOISE_PROBE_VARIABLE_CONTENT = '1' }
    if ($ViewerStallMs) { $env:NOISE_PROBE_DECODER_STALL_MS = "$ViewerStallMs" }
    $volumeCreated = $true
    DockerCall volume create $volume | Out-Null
    $mount = "source=$volume,target=/data"
    DockerCall run --rm --network none --mount $mount $ContainerImage init /data/identity | Out-Null
    $claim = ((DockerCall run --rm --network none --env NOISE_NATIVE_TRANSPORT --mount $mount $ContainerImage bootstrap /data/identity '127.0.0.1:47990') -join [Environment]::NewLine) | ConvertFrom-Json
    $containerStarted = $true
    $publishedPorts = if ($PerMemberLink) { Get-NativeLinkPublishArgs $linkPlan } else { '-p','127.0.0.1::47990/tcp' }
    $budgetArgs = @('--env', "NOISE_VIDEO_BUDGET_KBPS=$budget")
    if ($allocationTrial) {
        $budgetArgs = @('--env','NOISE_SERVER_UPLOAD_KBPS=75000')
        if ($PSBoundParameters.ContainsKey('AllocationPayloadKbps')) {
            $budgetArgs += @('--env', "NOISE_VIDEO_BUDGET_KBPS=$budget")
        }
    }
    DockerCall run -d --name $name --no-healthcheck --env NOISE_NATIVE_TRANSPORT --env NOISE_TCP_CONGESTION=reno @budgetArgs --mount $mount @publishedPorts $ContainerImage host /data/identity '0.0.0.0:47990' | Out-Null
    $hostImageId = $null
    try {
        $hostImageId = ((DockerCall inspect --format '{{.Image}}' $name) -join '').Trim()
    } catch {
        $runState.TelemetryErrors.Add("Failed to inspect host container image id: $($_.Exception.Message)")
    }
    $address = ((DockerCall port $name '47990/tcp') | Select-Object -First 1).Trim()
    $shaperImageId = $null
    if ($PerMemberLink) {
        $null = Install-NativeLink $linkPlan $name
        $addresses = Get-NativeLinkAddresses $linkPlan $name
        $shaperImageId = ((DockerCall image inspect --format '{{.Id}}' $linkPlan.shaper_image) -join '').Trim()
    }
    if ($ShapeLink) {
        $tc = @('run','--rm','--network',"container:$name",'--cap-add','NET_ADMIN','noise-shaper:calibration')
        DockerCall @tc ($sharedLink.rules -join ' && ') | Out-Null
        try {
            $shaperImageId = ((DockerCall image inspect --format '{{.Id}}' 'noise-shaper:calibration') -join '').Trim()
        } catch {
            $runState.TelemetryErrors.Add("Failed to inspect shaper image id: $($_.Exception.Message)")
        }
    }
    $owner = Join-Path $scratch 'owner.json'
    JoinMember $owner ($claim.url.Replace('127.0.0.1:47990',$address)) 'operator'
    $names = @('sender-a','sender-b','viewer')
    if ($linkViewers -eq 2) { $names += 'second-viewer' }
    $invite = CallMember $owner @{area='account';command=@{op='create_invite';expires_at=[DateTimeOffset]::UtcNow.AddMinutes(10).ToUnixTimeSeconds();max_uses=$names.Count}}
    $members = $names | ForEach-Object {
        $file = Join-Path $scratch "$_.json"
        JoinMember $file $invite.url $_
        $file
    }
    if ($PerMemberLink) {
        $memberLanes = @{ 0 = 'source_a' }
        if (!$SingleSource) { $memberLanes.Add(1, 'source_b') }
        if ($linkViewers -eq 2) { $memberLanes.Add(3, 'viewer_b') }
        foreach ($idx in $memberLanes.Keys) {
            $lane = $memberLanes[$idx]
            $members[$idx] = New-NativeLinkCredential $members[$idx] $addresses[$lane] (Join-Path $scratch "$lane.link.json")
        }
    }
    $children += StartPublisher $members[0] 21
    if (!$SingleSource) { $children += StartPublisher $members[1] 22 }
    $readyBy = (Get-Date).AddSeconds(15)
    do {
        foreach ($child in $children) {
            if ($child.Process.HasExited) {
                $errText = if ($child.Err.Wait(2000)) { $child.Err.Result } else { '' }
                throw "Native publisher stopped: $errText"
            }
        }
        $presence = CallMember $members[2] @{area='presence';command=@{channel=2}}
        $liveTracks = if ($null -ne $presence -and $null -ne $presence.tracks) { @($presence.tracks) } else { @() }
        if (@($publishedTracks | Where-Object { $_ -notin $liveTracks.track }).Count -eq 0) { break }
        if ((Get-Date) -gt $readyBy) { throw 'Timed out waiting for the native sources' }
        Start-Sleep -Milliseconds 100
    } while ($true)
    if ($MixedHdr) {
        $watchArgs = @('watch-mixed',$members[2],$members[3],'2','21','22',"$Seconds")
        if ($MixedPresentation -ne 'None') { $watchArgs += '--present-' + $MixedPresentation.ToLowerInvariant() }
    } else {
        $watchArgs = @('watch-live',$members[2],'2',($videoTracks -join ','),"$Seconds")
        if ($OpusVoice) { $watchArgs += @('--voice-peer',$members[0]) }
        if ($SourceGameAudio) { $watchArgs += '--external-game-audio' }
        elseif ($GameAudio) { $watchArgs += @('--game-sources',$members[0],$members[1]) }
        if ($PresentTiles) { $watchArgs += '--present-tiles' }
        if ($ObserveTiles) { $watchArgs += '--observe-tiles' }
        if ($PairWindowMs) { $watchArgs += @('--pair-ms',"$PairWindowMs") }
        if ($PaceBufferMs) { $watchArgs += @('--pace-ms',"$PaceBufferMs") }
    }
    if ($VerifyOffline) { $watchArgs += '--verify-offline' }
    $env:NOISE_PROBE_RESOURCE_SOURCE_PIDS = if ($Resources) { ($children.Process.Id -join ',') } else { $null }
    # Offline archives use the viewer's temp root; keep them inside this run's scratch.
    $priorTmp = $env:TMP
    $priorTemp = $env:TEMP
    try {
        $env:TMP = $scratch
        $env:TEMP = $scratch
        if ($PerMemberLink) { $linkBefore = Get-NativeLinkCounters $linkPlan $name }
        if ($allocationTrial) {
            $sourceB = if ($AutoJoinOrder) { $members[1] }
            $stepResult = Invoke-NativeAllocationStep $codec $watchArgs $members[0] $members[3] $linkPlan $name $scratch $Seconds $budget $AutoJoinOrder $sourceB
            $raw = $stepResult.primary_json
            $watchExit = $stepResult.primary_exit
        } elseif ($UplinkStep) {
            $uplinkResult = Invoke-UplinkStep $codec $watchArgs $scratch $linkPlan $name $Seconds
            $raw = $uplinkResult.primary_json
            $watchExit = $uplinkResult.primary_exit
        } else {
            $raw = & $codec @watchArgs
            $watchExit = $LASTEXITCODE
        }
        if ($PerMemberLink) { $linkAfter = Get-NativeLinkCounters $linkPlan $name }
    } finally {
        $env:TMP = $priorTmp
        $env:TEMP = $priorTemp
    }
    $rawText = if ($null -ne $raw) { (@($raw) -join [Environment]::NewLine).Trim() } else { '' }
    $report = $null
    if ($rawText.Length -gt 0) {
        try {
            $parsed = $rawText | ConvertFrom-Json
            if ($parsed -is [pscustomobject]) { $report = $parsed }
        } catch {
            $report = $null
        }
    }
    if ($watchExit -ne 0) {
        RecordFailure "Native playback failed with exit code $watchExit"
    } elseif ($null -eq $report) {
        RecordFailure 'Native playback exited 0 without a valid JSON report'
    }
    $reportTracks = if ($null -ne $report -and $null -ne $report.tracks) { @($report.tracks) } else { @() }
    $voiceTracks = if ($null -ne $report -and $null -ne $report.opus_voice) { @($report.opus_voice) } else { @() }
    if ($null -ne $report) {
        if ($GameAudio) {
            $game = $report.game_audio
            if ($null -eq $game -or !$game.identity_clean -or $game.unselected_b.packets -ne 0 -or $game.a.matched -lt 2 -or
                $null -eq $game.switch -or $null -ne $game.switch.error -or $game.b.matched -lt 2 -or $game.b.track -ne 7 -or $game.a.track -ne 6 -or
                $null -ne $game.connection_error) { RecordFailure 'Selected stereo audio or the post-sample switch failed identity or isolation checks' }
        }
        if ($PresentTiles) {
            $screen = $report.dxgi_presentation
            if ($null -eq $screen -or @($screen.slots).Count -ne 2 -or $null -ne $screen.last_error -or
                ($videoTracks.Count -eq 2 -and $screen.both_tracks_valid_presents -lt 2) -or
                ($videoTracks.Count -eq 1 -and ($screen.slots[0].distinct_presented_ids -lt 2 -or $screen.slots[1].submitted_from_decoder -ne 0)) -or
                @($screen.slots | Where-Object { $_.wrong_track_markers -or $_.stale_marker_corruptions -or $_.out_of_order_ids -or $_.invalid_markers }).Count) {
                RecordFailure 'Viewer backbuffer did not verify the expected tile identities'
            }
        }
        if ($ObserveTiles) {
            $observation = $report.viewer_window_capture
            if ($null -eq $observation -or $observation.window_closed_early -or $observation.capture_error -or
                @($observation.slots).Count -ne 2 -or $observation.sample_buffer_dropped -or
                ($videoTracks.Count -eq 2 -and $observation.both_tiles_valid_frames -lt 2) -or
                ($videoTracks.Count -eq 1 -and $observation.slots[1].distinct_within_window -ne 0) -or
                @($observation.slots | Where-Object { $_.foreign_ids -or $_.invalid_markers_after_first_valid -or
                    $_.backward_ids -or $_.reappeared_old_ids -or ($_.track -in $videoTracks -and $_.distinct_within_window -lt 2) }).Count) {
                RecordFailure 'Viewer window capture did not verify the expected tile identities'
            }
        }
        if ($reportTracks.Count -ne $videoTracks.Count * $viewerCount) {
            RecordFailure 'Missing native viewer path'
        }
        if ($OpusVoice -or $MixedHdr) {
            $distinctVoice = @($voiceTracks | ForEach-Object { $_.track } | Where-Object { $null -ne $_ } | Select-Object -Unique)
            if ($voiceTracks.Count -ne 2 -or $distinctVoice.Count -ne 2 -or !(4 -in $distinctVoice -and 5 -in $distinctVoice)) {
                RecordFailure "Missing Opus voice path (observed $($voiceTracks.Count) directional reports; tracks: $($distinctVoice -join ', '))"
            } else {
                $unhealthyVoice = @($voiceTracks | Where-Object {
                    $null -ne $_.connection_error -or
                    $null -eq $_.sender -or
                    $_.sender.sent -le 0 -or
                    $_.scheduled -le 0 -or
                    $_.packets_received -le 0 -or
                    $_.matched -le 0
                })
                if ($unhealthyVoice.Count -gt 0) {
                    RecordFailure "Opus voice path unhealthy on track(s) $($unhealthyVoice.track -join ', ')"
                }
            }
        }
        if ($VerifyOffline) {
            $offline = $report.offline_verification
            if ($null -eq $offline -or $offline.ok -ne $true) {
                $offlineFailures = if ($null -ne $offline) { $offline.failures | ConvertTo-Json -Depth 4 -Compress } else { 'null' }
                RecordFailure "Offline AV1 integrity check failed. $offlineFailures"
            }
            if (@(Get-ChildItem -LiteralPath $scratch -Filter 'noise-watch-verify-*' -Force -ErrorAction SilentlyContinue).Count) {
                RecordFailure 'Offline verification scratch was not removed'
            }
        }
    }
    # Always attempt remote sign-out cleanup and sender stats collection even when
    # viewer assertions failed, while handling acquisition failures gracefully and
    # never masking an earlier failure.
    $senderStats = [Collections.Generic.List[object]]::new()
    for ($i = 0; $i -lt $children.Count; $i++) {
        $child = $children[$i]
        $signedOut = $false
        try {
            CallMember $child.Member @{area='account';command=@{op='sign_out'}} | Out-Null
            $signedOut = $true
        } catch {
            $msg = "Sign-out failed for track $($child.Track): $($_.Exception.Message)"
            $runState.TelemetryErrors.Add($msg)
            RecordFailure $msg
        }
        $exited = $false
        try {
            $exitWaitMs = if ($SourceGameAudio) { 10000 } else { 5000 }
            $exited = $child.Process.HasExited -or $child.Process.WaitForExit($exitWaitMs)
        } catch {
            $msg = "Waiting for publisher track $($child.Track) failed: $($_.Exception.Message)"
            $runState.TelemetryErrors.Add($msg)
            RecordFailure $msg
        }
        if (!$exited) {
            $msg = if ($signedOut) { 'Publisher remained active after sign-out' } else { "Publisher for track $($child.Track) remained active" }
            $runState.TelemetryErrors.Add("track $($child.Track): $msg")
            RecordFailure $msg
            continue
        }
        try {
            if ($child.Out.Wait(2000)) {
                $statsLine = ($child.Out.Result -split '\r?\n' | Where-Object { $_.StartsWith('live_sender_stats=') } | Select-Object -Last 1)
                if ($statsLine) {
                    $senderStats.Add(($statsLine.Substring('live_sender_stats='.Length) | ConvertFrom-Json))
                } else {
                    $runState.TelemetryErrors.Add("Missing live_sender_stats for track $($child.Track)")
                }
            } else {
                $runState.TelemetryErrors.Add("Timed out reading sender stdout for track $($child.Track)")
            }
        } catch {
            $runState.TelemetryErrors.Add("Failed to collect sender stats for track $($child.Track): $($_.Exception.Message)")
        }
    }
    $publishedTracksReleased = $null
    try {
        $presence = CallMember $owner @{area='presence';command=@{channel=2}}
        $remainingTracks = if ($null -ne $presence -and $null -ne $presence.tracks) { @($presence.tracks) } else { @() }
        if ($remainingTracks.Count -gt 0) {
            $publishedTracksReleased = $false
            $runState.TelemetryErrors.Add("Signed-out publishers still own tracks: $($remainingTracks.track -join ', ')")
            RecordFailure 'Signed-out publishers still own their tracks'
        } else {
            $publishedTracksReleased = $true
        }
    } catch {
        $publishedTracksReleased = $null
        $msg = "Presence check after sign-out failed: $($_.Exception.Message)"
        $runState.TelemetryErrors.Add($msg)
        RecordFailure $msg
    }
    if ($null -ne $report) {
        if ($WindowCapture) {
            try {
                $scored = & $codec score-capture @videoTracks
                if ($LASTEXITCODE -ne 0) { throw "present-to-pixel scorer exited with $LASTEXITCODE" }
                if ($UplinkStep) {
                    $linkStep = Complete-UplinkStep $uplinkResult $report $scratch
                    $report | Add-Member -NotePropertyName sender_uplink_step -NotePropertyValue $linkStep
                }
                if ($AutoJoinOrder) {
                    $step = Complete-AutoAllocationStep $stepResult $report $scratch $codec
                    if ($SampleQuality) {
                        $qualityPhaseFile = Join-Path $scratch 'quality-phases.json'
                        @($step.phases + $step.transitions | Select-Object name,start_us,end_us) | ConvertTo-Json | Set-Content $qualityPhaseFile
                        $quality = & python (Join-Path $PSScriptRoot 'score-capture-quality.py') $scratch $qualityPhaseFile $AutoJoinOrder
                        if ($LASTEXITCODE -ne 0) { throw 'Failed to match original and decoded quality samples.' }
                        $step | Add-Member -NotePropertyName sampled_quality -NotePropertyValue (($quality -join [Environment]::NewLine) | ConvertFrom-Json)
                    }
                    $report | Add-Member -NotePropertyName auto_allocation -NotePropertyValue $step
                }
                if ($AllocationStep) {
                    $step = Complete-NativeAllocationStep $stepResult $report $scratch $codec
                    $report | Add-Member -NotePropertyName manual_allocation -NotePropertyValue $step
                    if (!$step.control_verified) { RecordFailure 'Manual target, grant, or measured rate did not follow the late viewer.' }
                }
                if ($SourceGameAudio) {
                    $audioScores = & $codec score-game-audio
                    if ($LASTEXITCODE -ne 0) { throw "source game audio scorer exited with $LASTEXITCODE" }
                    $audioStages = ($audioScores -join [Environment]::NewLine) | ConvertFrom-Json
                    if (@($audioStages).Count -ne 2 -or @($audioStages | Where-Object {
                        $_.phases.Count -ne 1 -or $_.phases[0].matched -lt 2
                    }).Count) { throw 'Incomplete source-to-viewer game audio measurements' }
                    $report | Add-Member -Force -NotePropertyName source_game_audio_stages -NotePropertyValue $audioStages
                }
                if ($CaptureTrace) {
                    # The scratch directory also holds member credentials. Only
                    # only explicitly named timing files belong in the ZIP.
                    $ledgers = foreach ($track in $videoTracks) {
                        $suffixes = @('.json','.presents.json','.view.json')
                        if ($VariableCadence) { $suffixes += '.slots.json' }
                        if ($PresentTiles) { $suffixes += '.dxgi.json' }
                        if ($ObserveTiles) { $suffixes += '.composed.json' }
                        if ($GameAudio -and $track -eq 21) { $suffixes += '.game.json' }
                        foreach ($suffix in $suffixes) {
                            Join-Path $scratch "source-${track}$suffix"
                        }
                    }
                    if ($SourceGameAudio) {
                        foreach ($audioTrack in 6,7) {
                            foreach ($part in 'source','sender','view') {
                                $ledgers += Join-Path $scratch "game-$part-$audioTrack.json"
                            }
                        }
                    }
                    if ($AutoJoinOrder) {
                        foreach ($track in $publishedTracks | Where-Object { $_ -notin $videoTracks }) {
                            $ledgers += Join-Path $scratch "source-$track.json"
                            $ledgers += Join-Path $scratch "source-$track.presents.json"
                        }
                        foreach ($track in $stepResult.late_tracks) {
                            foreach ($suffix in 'view','dxgi','composed') {
                                $ledgers += Join-Path $stepResult.secondary_dir "late-source-$track.$suffix.json"
                            }
                        }
                    }
                    if ($SampleQuality) { $ledgers += Join-Path $scratch 'quality-errors.json' }
                    $bundle = Join-Path $scratch 'timing.zip'
                    if ($AllocationStep) {
                        $ledgers += Join-Path $stepResult.secondary_dir 'second-viewer-pixels.json'
                        if ($PresentTiles) { $ledgers += Join-Path $stepResult.secondary_dir 'second-viewer-dxgi.json' }
                        if ($ObserveTiles) { $ledgers += Join-Path $stepResult.secondary_dir 'second-viewer-composed.json' }
                    }
                    Compress-Archive -LiteralPath $ledgers -DestinationPath $bundle
                    [IO.File]::Move($bundle, $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($CaptureTrace))
                }
                $stages = ($scored -join [Environment]::NewLine) | ConvertFrom-Json
                if (@($stages).Count -ne $videoTracks.Count -or @($stages | Where-Object {
                    $_.eligible_successful_presents -lt 2 -or $_.capture_marker_to_decoded_pixel.matched -lt 2
                }).Count) { throw 'Insufficient matched window capture IDs' }
                $report | Add-Member -Force -NotePropertyName generated_window_stages -NotePropertyValue @($stages)
                if (@($stages | Where-Object { $null -eq $_.missing_scheduled_source_presents }).Count -eq 0) {
                    $completeFixture = @($stages | Where-Object { $_.missing_scheduled_source_presents -ne 0 }).Count -eq 0
                    $report | Add-Member -Force -NotePropertyName source_cadence_complete -NotePropertyValue $completeFixture
                }
            } catch {
                $runState.TelemetryErrors.Add($_.Exception.Message)
                RecordFailure $_.Exception.Message
            }
        }
        $report | Add-Member -Force -NotePropertyName published_tracks_released -NotePropertyValue $publishedTracksReleased
        if ($senderStats.Count -gt 0) {
            $report | Add-Member -Force -NotePropertyName publishers -NotePropertyValue $senderStats.ToArray()
        }
        $report | Add-Member -Force -NotePropertyName requested_kbps_per_stream -NotePropertyValue ($Mbps * 1000)
        $conditions = [ordered]@{
            windows_probe_sha256 = $codecStaged.Sha256
            windows_client_probe_sha256 = $clientStaged.Sha256
            windows_probe_source = $codecStaged.Source
            windows_client_probe_source = $clientStaged.Source
            staged_probe_copies = $true
            playback_harness_sha256 = $playbackScriptHash
            host_image = $ContainerImage
            host_image_id = $hostImageId
            viewer_accounts = $linkViewers
            video_budget_kbps = $budget
            manual_allocation_trial = [bool]$AllocationStep
            sender_uplink_step = [bool]$UplinkStep
            auto_sender_uplink = [bool]$AutoUplink
            serial_viewer_setup = [bool]$SerialSetup
            sampled_quality = [bool]$SampleQuality
            auto_join_order = $AutoJoinOrder
            published_video_tracks = $publishedTracks
            video_tracks = $videoTracks
            pair_window_ms = $PairWindowMs
            pace_buffer_ms = $PaceBufferMs
            variable_cadence = [bool]$VariableCadence
            decoder_stall_ms = $ViewerStallMs
            transport = 'tcp'
            tcp_listener_congestion = 'reno'
            source_size = @($Width,$Height)
            source_fps = $Fps
            offline_verification = [bool]$VerifyOffline
            opus_voice = [bool]($OpusVoice -or $MixedHdr)
            generated_window_capture = [bool]$WindowCapture
            present_tiles = [bool]$PresentTiles
            mixed_presentation = $MixedPresentation
            observe_tiles = [bool]$ObserveTiles
            stereo_game_audio = [bool]$GameAudio
            source_process_game_audio = [bool]$SourceGameAudio
        }
        if ($allocationTrial) {
            $conditions.allocation_harness_sha256 = $allocationHarnessHash
            if ($SampleQuality) { $conditions.quality_scorer_sha256 = $qualityScorerHash }
        }
        if ($ShapeLink -or $PerMemberLink) {
            $conditions.shaper_image_id = $shaperImageId
        }
        if ($ShapeLink) {
            $conditions.shared_link_delay_ms_per_leg = $sharedLink.delay_ms_per_leg
            $conditions.shared_link_emulated_round_trip_delay_ms = $sharedLink.emulated_round_trip_delay_ms
        }
        if ($PerMemberLink) {
            $conditions.per_member_harness_sha256 = $linkScriptHash
            $offered = @{ source_a = $Mbps * 1000 }
            if (!$SingleSource) { $offered.source_b = $Mbps * 1000 }
            if ($AutoJoinOrder) {
                $sharedSeconds = $stepResult.secondary_report.sample_seconds
                $aloneA = if ($AutoJoinOrder -eq 'DualFirst') { $budget / 2 } else { 50000 }
                $aloneB = if ($AutoJoinOrder -eq 'DualFirst') { $budget / 2 } else { 0 }
                $sharedKbps = [math]::Floor($budget / 3)
                $offered.source_a = ($aloneA * ($Seconds-$sharedSeconds) + $sharedKbps * $sharedSeconds) / $Seconds
                $offered.source_b = ($aloneB * ($Seconds-$sharedSeconds) + $sharedKbps * $sharedSeconds) / $Seconds
            }
            $senderBytes = @{}
            foreach ($sender in $senderStats) {
                $class = if ($sender.track -eq 21) { 'source_a' } else { 'source_b' }
                $senderBytes[$class] = $sender.encoded_bytes_with_headers
            }
            $diag = Test-NativeLinkTraffic $linkPlan $linkBefore $linkAfter -SampleSeconds $Seconds -OfferedKbps $offered -SenderBytes $senderBytes
            $wallSeconds = ([DateTimeOffset]::Parse($linkAfter.taken_at) - [DateTimeOffset]::Parse($linkBefore.taken_at)).TotalSeconds
            $diag | Add-Member -NotePropertyName host_snapshot_return_interval_seconds -NotePropertyValue $wallSeconds
            $report | Add-Member -NotePropertyName per_member_link -NotePropertyValue $diag
            if (!$diag.ok) { RecordFailure ($diag.failures -join '. ') }
        }
        $report | Add-Member -Force -NotePropertyName conditions -NotePropertyValue $conditions
        if ($ShapeLink) {
            $link = [ordered]@{}
            foreach ($k in $sharedLink.report.Keys) { $link[$k] = $sharedLink.report[$k] }
            try {
                $link.ingress = (((DockerCall @tc 'tc -j -s qdisc show dev noise-ifb') -join [Environment]::NewLine) | ConvertFrom-Json)
            } catch {
                $link.ingress = $null
                $msg = "Failed to collect ingress qdisc counters: $($_.Exception.Message)"
                $link.ingress_error = $msg
                $runState.TelemetryErrors.Add($msg)
            }
            try {
                $link.egress = (((DockerCall @tc 'tc -j -s qdisc show dev eth0') -join [Environment]::NewLine) | ConvertFrom-Json)
            } catch {
                $link.egress = $null
                $msg = "Failed to collect egress qdisc counters: $($_.Exception.Message)"
                $link.egress_error = $msg
                $runState.TelemetryErrors.Add($msg)
            }
            $report | Add-Member -Force -NotePropertyName shared_link -NotePropertyValue $link
        }
        $misses = @($reportTracks | Where-Object {
            $null -eq $_.same_host_scheduled_to_pixel -or !$_.same_host_scheduled_to_pixel.deadline_met -or $_.max_pixel_gap_us -gt 250000
        })
        $voiceMisses = if ($OpusVoice -or $MixedHdr) {
            @($voiceTracks | Where-Object { !$_.deadline_met })
        } else {
            @()
        }
        if (!$MixedHdr) {
            $voiceDeadlinesMet = if ($OpusVoice) { $voiceTracks.Count -eq 2 -and $voiceMisses.Count -eq 0 } else { $true }
            $deadlinesMet = ($reportTracks.Count -eq $videoTracks.Count * $viewerCount -and $misses.Count -eq 0 -and $voiceDeadlinesMet)
            if ($GameAudio) {
                $voiceTailMisses = @($voiceTracks | Where-Object { !$_.post_sample_tail.deadline_met })
                $deadlinesMet = $deadlinesMet -and $report.game_audio.deadline_met -and $voiceTailMisses.Count -eq 0
            }
            if ($SourceGameAudio) {
                $original = @($report.source_game_audio_stages | Where-Object { $_.track -eq 6 })
                $phase = if ($original.Count -eq 1) { $original[0].phases[0] }
                $deadlinesMet = $deadlinesMet -and $null -ne $phase -and $phase.phase -eq 'sample' -and
                    $phase.scheduled -eq $Seconds * 100 -and $phase.on_time_75ms -ge [math]::Ceiling($phase.scheduled * 0.95)
            }
            if ($PresentTiles) {
                $screenMisses = @($report.generated_window_stages | Where-Object {
                    !$_.present_to_viewer_present_return.deadline_met -or ($_.variable_cadence.max_active_viewer_present_gap_us ?? $_.max_viewer_present_gap_us) -gt 250000 -or
                        ($null -ne $_.viewer_present_continuity -and !$_.viewer_present_continuity.within_limit)
                })
                $deadlinesMet = $deadlinesMet -and @($report.generated_window_stages).Count -eq $videoTracks.Count -and $screenMisses.Count -eq 0
            }
            if ($ObserveTiles) {
                $observationMisses = @($report.generated_window_stages | Where-Object {
                    !$_.present_to_viewer_wgc_readback.deadline_met -or ($_.variable_cadence.max_active_viewer_wgc_gap_us ?? $_.max_viewer_wgc_gap_us) -gt 250000 -or
                        ($null -ne $_.viewer_capture_continuity -and !$_.viewer_capture_continuity.within_limit)
                })
                $observedOnTime = @($report.generated_window_stages).Count -eq $videoTracks.Count -and $observationMisses.Count -eq 0
                $report | Add-Member -Force -NotePropertyName viewer_capture_deadlines_met -NotePropertyValue $observedOnTime
                $deadlinesMet = $deadlinesMet -and $observedOnTime
            }
            if ($UplinkStep) { $deadlinesMet = $deadlinesMet -and $report.sender_uplink_step.checkpoint_met }
            if ($AutoUplink -and ($senderStats.Count -ne $sourceCount -or @($senderStats | Where-Object { !$_.auto_uplink.enabled }).Count)) {
                RecordFailure 'A publisher did not run the requested automatic sender uplink control.'
            }
            if ($AutoJoinOrder) {
                $autoOk = [bool]$report.auto_allocation.checkpoint_met
                $report | Add-Member -NotePropertyName allocation_checkpoint_met -NotePropertyValue $autoOk
                $deadlinesMet = $deadlinesMet -and $autoOk
            }
            if ($AllocationStep) {
                $allocationOk = [bool]($report.manual_allocation.control_verified -and $report.manual_allocation.phase_media_deadlines_met -and
                    $report.manual_allocation.incumbent_transitions_met -and
                    $report.manual_allocation.late_viewer.same_host_scheduled_to_pixel.deadline_met -and
                    $report.manual_allocation.late_viewer.max_pixel_gap_us -le 250000)
                if ($ObserveTiles) {
                    $late = $report.manual_allocation.late_viewer_stages
                    $allocationOk = $allocationOk -and $late.present_to_viewer_wgc_readback.deadline_met -and
                        $late.max_viewer_wgc_gap_us -le 250000 -and $late.viewer_capture_continuity.within_limit
                }
                $report | Add-Member -NotePropertyName allocation_checkpoint_met -NotePropertyValue $allocationOk
                $deadlinesMet = $deadlinesMet -and $allocationOk
            }
            $report | Add-Member -Force -NotePropertyName playback_deadlines_met -NotePropertyValue $deadlinesMet
        }
        if ($runState.TelemetryErrors.Count -gt 0) {
            $report | Add-Member -Force -NotePropertyName telemetry_errors -NotePropertyValue $runState.TelemetryErrors.ToArray()
        }
        if ($WindowCapture -and $null -ne $report.source_cadence_complete) {
            $verified = $report.playback_deadlines_met -and $report.source_cadence_complete -and
                $publishedTracksReleased -and !$runState.Failure -and !$runState.TelemetryErrors.Count
            $report | Add-Member -Force -NotePropertyName capture_checkpoint_met -NotePropertyValue ([bool]$verified)
        }
        $report | ConvertTo-Json -Depth 10
        if ($AssertDeadlines -and !$report.playback_deadlines_met) {
            $lateVideo = @($misses | ForEach-Object { $_.track } | Where-Object { $null -ne $_ })
            $lateVoice = @($voiceMisses | ForEach-Object { $_.track } | Where-Object { $null -ne $_ })
            $parts = @()
            if ($lateVideo.Count -gt 0) { $parts += "Late video paths $($lateVideo -join ', ')" }
            if ($lateVoice.Count -gt 0) { $parts += "Late voice paths $($lateVoice -join ', ')" }
            $detail = if ($parts.Count -gt 0) { ($parts -join '; ') + ', see the per-path scores.' } else { 'See the per-path scores.' }
            RecordFailure "Native member deadline missed. $detail"
        }
    } elseif ($rawText.Length -gt 0) {
        $raw
    }
    if ($null -ne $runState.Failure) {
        throw $runState.Failure
    }
} finally {
    $ErrorActionPreference = 'Continue'
    foreach ($child in $children) {
        try {
            if ($null -ne $child.Process) {
                if (!$child.Process.HasExited) {
                    try { $child.Process.Kill() } catch {}
                    try { [void]$child.Process.WaitForExit(5000) } catch {}
                }
                $child.Process.Dispose()
            }
        } catch {}
    }
    if ($containerStarted) {
        try { docker rm -f $name 2>$null | Out-Null } catch {}
    }
    if ($volumeCreated) {
        try { docker volume rm $volume 2>$null | Out-Null } catch {}
    }
    if ($scratch -and (Test-Path -LiteralPath $scratch)) {
        try {
            $resolved = (Resolve-Path -LiteralPath $scratch).Path
            if ((Split-Path -Parent $resolved) -eq $tempRoot -and (Split-Path -Leaf $resolved) -eq $name) {
                for ($attempt = 0; $attempt -lt 5; $attempt++) {
                    try {
                        Remove-Item -LiteralPath $resolved -Force -Recurse -ErrorAction Stop
                        break
                    } catch {
                        if ($attempt -lt 4) { Start-Sleep -Milliseconds 100 }
                    }
                }
            }
        } catch {}
    }
    $env:NOISE_NATIVE_TRANSPORT = $priorMode
    $env:NOISE_PROBE_WINDOW_TIMING = $priorWindowTiming
    $env:NOISE_PROBE_RESOURCE_SOURCE_PIDS = $priorResourcePids
    $env:NOISE_PROBE_LOCAL_CLOCK_DIR = $priorClock
    foreach ($key in $cadenceEnv.Keys) {
        if ($null -eq $cadenceEnv[$key]) { Remove-Item -LiteralPath "Env:$key" -ErrorAction SilentlyContinue }
        else { [Environment]::SetEnvironmentVariable($key, $cadenceEnv[$key]) }
    }
    if ($pushedLocation) {
        try { Pop-Location } catch {}
    }
}
