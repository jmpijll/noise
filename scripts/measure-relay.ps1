param(
    [ValidateSet('Windows','Linux','Both')][string]$Origin = 'Both',
    [ValidateRange(1,120)][int]$Seconds = 60,
    [ValidateRange(1,20)][int]$Repeats = 3,
    [ValidateSet(25,50,100)][int[]]$Profiles = @(25,50,100),
    [ValidateSet('Synthetic','AV1')][string]$Payload = 'Synthetic',
    [ValidateSet('preencoded','streamed','clocked')][string]$Av1Mode = 'preencoded',
    [switch]$LiveDecode,
    [switch]$NativeDetail,
    [switch]$NativeDecode,
    [switch]$NativeEncode,
    [switch]$OpusVoice,
    [ValidateRange(1,600)][int]$Av1Gop,
    [ValidateRange(1,18000)][int]$DropAv1Frame,
    [ValidateRange(0,30)][int]$Av1WarmupSeconds = 3,
    [ValidateSet('udp','tcp')][string]$Transport = 'udp',
    [ValidateSet('system','reno')][string]$TcpCongestion = 'system',
    [switch]$ShareVoiceCarrier,
    [switch]$SeparateVoiceReceiver,
    [switch]$SharedViewer,
    [switch]$DisableShaperOffload
)
$ErrorActionPreference = 'Stop'
if ($NativeDecode) {
    if ($Origin -ne 'Windows') { throw 'Native NVDEC requires -Origin Windows.' }
    $LiveDecode = $true
}
if ($NativeEncode) {
    if ($Origin -ne 'Windows') { throw 'Native NVENC requires -Origin Windows.' }
    $NativeDetail = $true
}
if ($OpusVoice -and ($Payload -ne 'AV1' -or $Origin -ne 'Windows')) { throw 'Use -Origin Windows -Payload AV1 for the Opus measurement.' }
if ($Av1Mode -ne 'preencoded' -and $Payload -ne 'AV1') { throw 'Use -Payload AV1 for live encoding.' }
if ($LiveDecode -and $Av1Mode -ne 'clocked') { throw 'Use -Av1Mode clocked for decoded pixel timing.' }
if ($NativeDetail -and $Av1Mode -ne 'clocked') { throw 'Use -Av1Mode clocked for native-resolution fixtures.' }
function DockerCmd {
    & docker @args
    if ($LASTEXITCODE -ne 0) { throw "Docker exited with code $LASTEXITCODE" }
}
function HostCounters {
    $ip = [Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties()
    if ($Transport -eq 'udp') { $ip.GetUdpIPv4Statistics() | ConvertTo-Json } else { $ip.GetTcpIPv4Statistics() | ConvertTo-Json }
}
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$run = 'noise-relay-' + [guid]::NewGuid().ToString('N')
$resultDir = Join-Path $repo "results/$run"
$state = "$run-state"
$observer = "$run-queues"
$network = "$run-net"
$target = (New-Item -Force -ItemType Directory (Join-Path $repo 'target')).FullName
$credentials = (New-Item -ItemType Directory (Join-Path $target $run)).FullName
New-Item -ItemType Directory -Force $resultDir | Out-Null
Push-Location $repo
$previousTransport = $env:NOISE_NATIVE_TRANSPORT
try {
    $env:NOISE_NATIVE_TRANSPORT = $Transport
    DockerCmd build --target relay -t noise-relay:calibration . | Out-Host
    $linuxProbe = if ($Payload -eq 'AV1') { 'codec-probe' } else { 'probe' }
    if ($Origin -ne 'Windows') { DockerCmd build --target $linuxProbe -t "noise-${linuxProbe}:calibration" . | Out-Host }
    DockerCmd build --target shaper -t noise-shaper:calibration . | Out-Host
    if ($Origin -ne 'Linux') {
        $binary = if ($Payload -eq 'AV1') { 'noise-codec-probe' } else { 'noise-probe' }
        $enabled = @()
        if ($NativeDecode -or $NativeEncode) { $enabled += 'native-nvidia' }
        if ($OpusVoice) { $enabled += 'opus-audio' }
        $features = if ($enabled.Count) { @('--features', ($enabled -join ',')) } else { @() }
        cargo build --locked --release --bin $binary @features
        if ($LASTEXITCODE -ne 0) { throw 'Windows probe build failed' }
    }
    DockerCmd info --format '{{.OperatingSystem}} {{.KernelVersion}} {{.ServerVersion}}' | Set-Content "$resultDir/engine.txt"
    $images = @('noise-relay:calibration', 'noise-shaper:calibration')
    if ($Origin -ne 'Windows') { $images += "noise-${linuxProbe}:calibration" }
    DockerCmd image inspect --format '{{.Id}}' @images | Set-Content "$resultDir/images.txt"
    $manifest = [ordered]@{
        created_utc = [DateTimeOffset]::UtcNow.ToString('o')
        origin = $Origin
        transport = $Transport
        tcp_congestion = $TcpCongestion
        profiles_mbps_per_video = @($Profiles)
        seconds_per_sample = $Seconds
        repeats = $Repeats
        payload = $Payload
        av1_mode = $Av1Mode
        av1_warmup_seconds = $Av1WarmupSeconds
        av1_gop_override = $Av1Gop
        drop_sequence = $DropAv1Frame
        native_encode = [bool]$NativeEncode
        native_decode = [bool]$NativeDecode
        native_detail = [bool]$NativeDetail
        live_decode = [bool]$LiveDecode
        opus_voice = [bool]$OpusVoice
        delay_ms_per_leg = 10
        shared_cap_multiplier = 2.5
        shaper_offload_disabled = [bool]$DisableShaperOffload
        shared_voice_carrier = [bool]$ShareVoiceCarrier
        separate_voice_receiver = [bool]$SeparateVoiceReceiver
        shared_viewer = [bool]$SharedViewer
    }
    if ($Origin -ne 'Linux') {
        $manifest.windows_probe_sha256 = (Get-FileHash -LiteralPath "./target/release/$binary.exe" -Algorithm SHA256).Hash
        $manifest.windows_version = [Environment]::OSVersion.VersionString
    }
    $manifest | ConvertTo-Json | Set-Content -Encoding utf8 "$resultDir/conditions.json"
    DockerCmd network create $network | Out-Null
    DockerCmd volume create $state | Out-Null
    DockerCmd run --rm --network none --mount "source=$state,target=/data" noise-relay:calibration init /data/identity | Out-Host
    DockerCmd run -d --name $run --network $network --no-healthcheck --env NOISE_NATIVE_TRANSPORT --env NOISE_CONGESTION --env "NOISE_TCP_CONGESTION=$TcpCongestion" -p "127.0.0.1::47990/$Transport" --mount "source=$state,target=/data,readonly" noise-relay:calibration serve /data/identity '0.0.0.0:47990' | Out-Null
    $published = (DockerCmd port $run "47990/$Transport").Trim()
    $Transport | Set-Content "$resultDir/transport.txt"
    if ($Transport -eq 'tcp') { $TcpCongestion | Set-Content "$resultDir/tcp-congestion.txt" }
    $bridge = (DockerCmd inspect --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' $run).Trim() + ':47990'
    if ($Origin -ne 'Linux') { DockerCmd cp "${run}:/data/identity/client/." $credentials }
    $tc = @('run','--rm','--cap-add','NET_ADMIN','--network',"container:$run",'noise-shaper:calibration')
    DockerCmd @tc 'ip link add noise-ifb type ifb && ip link set noise-ifb up && tc qdisc add dev eth0 handle ffff: ingress && tc filter add dev eth0 parent ffff: protocol ip prio 1 u32 match u32 0 0 action mirred egress redirect dev noise-ifb'
    if ($DisableShaperOffload) {
        DockerCmd @tc 'ethtool -K eth0 tso off gso off gro off && ethtool -K noise-ifb tso off gso off gro off'
    }
    DockerCmd @tc 'ethtool -k eth0 && ethtool -k noise-ifb' | Set-Content "$resultDir/offloads.txt"
    $origins = if ($Origin -eq 'Both') { @('Linux','Windows') } else { @($Origin) }
    $missed = @()
    foreach ($path in $origins) {
        foreach ($rate in $Profiles) {
            $shared = $rate * 2500
            $sender = $rate * 1250
            DockerCmd @tc "tc qdisc replace dev eth0 root netem delay 10ms limit 4096 rate ${shared}kbit"
            if ($path -eq 'Linux') {
                $ipProtocol = if ($Transport -eq 'tcp') {6} else {17}
                $classes = @(
                    'tc qdisc replace dev noise-ifb root handle 1: prio bands 3 priomap 2 2 2 2 2 2 2 2 2 2 2 2 2 2 2 2',
                    "tc qdisc replace dev noise-ifb parent 1:1 handle 10: netem delay 10ms limit 4096 rate ${sender}kbit",
                    "tc qdisc replace dev noise-ifb parent 1:2 handle 20: netem delay 10ms limit 4096 rate ${sender}kbit",
                    'tc qdisc replace dev noise-ifb parent 1:3 handle 30: netem delay 10ms limit 4096',
                    "tc filter replace dev noise-ifb parent 1: protocol ip prio 1 u32 match ip protocol $ipProtocol 0xff match ip sport 40101 0xffff flowid 1:1",
                    "tc filter replace dev noise-ifb parent 1: protocol ip prio 2 u32 match ip protocol $ipProtocol 0xff match ip sport 40102 0xffff flowid 1:2"
                )
                DockerCmd @tc ($classes -join ' && ')
            } else {
                # The port publisher translates source ports on the Windows route.
                DockerCmd @tc "tc qdisc replace dev noise-ifb root netem delay 10ms limit 4096 rate ${shared}kbit"
            }
            foreach ($repeat in 1..$Repeats) {
                $stem = Join-Path $resultDir "$path-$rate-$repeat"
                $counters = 'tc -s qdisc show dev eth0 && tc -s qdisc show dev noise-ifb && cat /proc/net/snmp /proc/net/netstat'
                DockerCmd @tc $counters | Set-Content "$stem-before.txt"
                if ($path -eq 'Windows') { HostCounters | Set-Content "$stem-host-before.txt" }
                # Sampling from the same network namespace needs no packet
                # capture or privileged host process. Read both queues once a second.
                $sampleQueues = @'
while :; do
    egress=$(tc -j -s qdisc show dev eth0)
    ingress=$(tc -j -s qdisc show dev noise-ifb)
    printf '{"unix_ms":%s,"egress":%s,"ingress":%s}\n' "$(date +%s%3N)" "$egress" "$ingress"
    sleep 1
done
'@
                DockerCmd run -d --name $observer --network "container:$run" noise-shaper:calibration ($sampleQueues.Replace("`r", '')) | Out-Null
                if ($Payload -eq 'AV1') {
                    $decoder = if ($LiveDecode) { 'cuvid' } else { 'auto' }
                    $probeArgs = @('--mode',$Av1Mode,'--encoder','nvenc','--decoder',$decoder,'--warmup-seconds',"$Av1WarmupSeconds",'--seconds',"$Seconds",'--mbps',"$rate",'--json')
                    if ($Av1Mode -eq 'preencoded') { $probeArgs += @('--fixture-seconds','2') }
                    if ($LiveDecode) { $probeArgs += '--live-decode' }
                    if ($NativeDecode) { $probeArgs += '--native-decode' }
                    if ($NativeEncode) { $probeArgs += '--native-encode' }
                    if ($OpusVoice) { $probeArgs += '--opus-voice' }
                    if ($NativeDetail) { $probeArgs += '--native-detail' }
                    if ($Av1Gop) { $probeArgs += @('--gop',"$Av1Gop") }
                    if ($DropAv1Frame) { $probeArgs += @('--inject-drop-seq',"$DropAv1Frame") }
                    if ($ShareVoiceCarrier) { $probeArgs += '--share-voice-carrier' }
                    if ($SeparateVoiceReceiver) { $probeArgs += '--separate-voice-receiver' }
                    if ($SharedViewer) { $probeArgs += '--shared-viewer' }
                    $report = if ($path -eq 'Linux') {
                        & docker run --rm --gpus all --env NOISE_NATIVE_TRANSPORT --env NOISE_PROBE_FIXED_PORTS=1 --network $network --mount "source=$state,target=/data,readonly" noise-codec-probe:calibration --client-dir /data/identity/client --server $bridge @probeArgs
                    } else {
                        & ./target/release/noise-codec-probe.exe --client-dir $credentials --server $published @probeArgs
                    }
                    $status = $LASTEXITCODE
                    $report | Set-Content -Encoding utf8 "$stem.json"
                    $summary = $report -join [Environment]::NewLine | ConvertFrom-Json
                    if ($null -eq $summary.thresholds) { throw "No benchmark report for $path $rate Mbps trial $repeat" }
                    $pixel = if ($LiveDecode) { " decodedPixelDeadlines=$($summary.live_pixel_deadline_met)" } else { '' }
                    $audio = if ($OpusVoice) { " opusPcmDeadlines=$($summary.opus_voice.deadline_met -join ',')" } else { '' }
                    Write-Host "$path $rate Mbps trial $repeat  decode=$($summary.decode_integrity_ok) deadlines=$($summary.relay_deadline_met)$pixel$audio"
                    if ($status -ne 0) { $missed += "$path $rate Mbps trial $repeat" }
                } elseif ($path -eq 'Linux') {
                    DockerCmd run --rm --env NOISE_NATIVE_TRANSPORT --env NOISE_PROBE_FIXED_PORTS=1 --network $network --mount "source=$state,target=/data,readonly" noise-probe:calibration /data/identity/client $bridge frames $rate $Seconds | Tee-Object -FilePath "$stem.txt"
                } else {
                    & ./target/release/noise-probe.exe $credentials $published frames $rate $Seconds | Tee-Object -FilePath "$stem.txt"
                    if ($LASTEXITCODE -ne 0) { throw 'Windows probe failed' }
                }
                DockerCmd @tc $counters | Set-Content "$stem-after.txt"
                if ($path -eq 'Windows') { HostCounters | Set-Content "$stem-host-after.txt" }
                DockerCmd logs $observer | Set-Content -Encoding utf8 "$stem-queues.jsonl"
                DockerCmd rm -f $observer | Out-Null
            }
        }
    }
    Write-Host "Relay measurements saved to $resultDir"
    docker logs $run 2>&1 | Set-Content "$resultDir/relay.txt"
    if ($missed.Count) { throw "AV1 thresholds missed in $($missed -join ', ')" }
} finally {
    # These resource names contain a fresh GUID and belong only to this run.
    $ErrorActionPreference = 'Continue'
    docker rm -f $observer 2>$null | Out-Null
    docker rm -f $run 2>$null | Out-Null
    docker volume rm $state 2>$null | Out-Null
    docker network rm $network 2>$null | Out-Null
    $resolved = (Resolve-Path -LiteralPath $credentials).Path
    if ((Split-Path -Parent $resolved) -eq $target -and (Split-Path -Leaf $resolved) -eq $run) {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
    Pop-Location
    $env:NOISE_NATIVE_TRANSPORT = $previousTransport
}
