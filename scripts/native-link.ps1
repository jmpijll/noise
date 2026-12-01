# Per-member upstream caps for the signed-in native playback harness.
#
# Dot-source this file. Every member still talks to the one authenticated relay
# inside one container. Each member class reaches it through its own
# Docker-published container TCP port. An nftables REDIRECT inside the relay's
# own network namespace sends the extra ports to the listener on 47990, so the
# relay, its identity and its pin are unchanged. tc ingress runs before
# netfilter PREROUTING and tc egress after the reply de-NAT, so the HTB
# classifiers see the original per-class port in both directions:
#
#   client -> relay (uplink):   eth0 ingress -> ifb noise-up, u32 on dport
#   relay  -> client (downlink): eth0 egress root,            u32 on sport
#
# Nothing touches the Windows host, the Docker VM, or other containers; the
# rules die with the relay's network namespace.
#
# Host order (the caller owns the container lifecycle):
#   1. $plan = New-NativeLinkPlan -Sources 2 -Viewers 1 -SourceUpKbps 30000 ...
#   2. docker run -d ... (Get-NativeLinkPublishArgs $plan) <relay image> host /data/identity 0.0.0.0:47990
#   3. Install-NativeLink $plan $container        # before ANY client connects
#   4. $addr = Get-NativeLinkAddresses $plan $container
#   5. Join owner and members using $addr.viewer (the invite carries that address).
#   6. New-NativeLinkCredential for each publisher (and the second viewer):
#      publishers' video plus their --game-audio-track run from the clone.
#   7. $before = Get-NativeLinkCounters $plan $container  (just before watch)
#   8. run watch; $after = Get-NativeLinkCounters ...
#   9. $diag = Test-NativeLinkTraffic $plan $before $after -SampleSeconds $Seconds -OfferedKbps @{source_a=...}
#      Add $diag to the report; throw if !$diag.ok (fails closed).

$script:NativeLinkShaperImage = 'noise-shaper:calibration'
$script:NativeLinkListenPort = 47990
# Fixed container ports and HTB minor ids per member class.
$script:NativeLinkClasses = [ordered]@{
    viewer   = @{ Port = 47990; Minor = 10 }
    source_a = @{ Port = 47991; Minor = 11 }
    source_b = @{ Port = 47992; Minor = 12 }
    viewer_b = @{ Port = 47993; Minor = 13 }
}
$script:NativeLinkDefaultMinor = 99

function New-NativeLinkPlan {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][ValidateRange(1,2)][int]$Sources,
        [Parameter(Mandatory)][ValidateRange(1,2)][int]$Viewers,
        # Upstream (member -> relay) cap per publisher, each its own HTB class.
        [Parameter(Mandatory)][ValidateRange(64,10000000)][int]$SourceUpKbps,
        # Downstream (relay -> member) cap per publisher (control, voice, NACKs).
        [ValidateRange(64,10000000)][int]$SourceDownKbps = 0,
        [ValidateRange(64,10000000)][int]$ViewerUpKbps = 0,
        [ValidateRange(64,10000000)][int]$ViewerDownKbps = 0,
        [ValidateRange(64,10000000)][int]$ServerUploadKbps = 0,
        [ValidateRange(0,500)][int]$DelayMsPerLeg = 10,
        [ValidateRange(64,100000)][int]$QueueLimitPackets = 4096,
        [string]$ShaperImage = $script:NativeLinkShaperImage
    )
    # Unset downlink/viewer caps fall back to the publisher upstream cap so a
    # missing value never means "unlimited" by accident.
    if (!$SourceDownKbps) { $SourceDownKbps = $SourceUpKbps }
    if (!$ViewerUpKbps) { $ViewerUpKbps = $SourceUpKbps }
    if (!$ViewerDownKbps) { $ViewerDownKbps = $SourceUpKbps * $Sources }
    if (!$ServerUploadKbps) { $ServerUploadKbps = $ViewerDownKbps * $Viewers }
    $members = [Collections.Generic.List[object]]::new()
    $add = {
        param($name, $role, $up, $down)
        $c = $script:NativeLinkClasses[$name]
        $members.Add([pscustomobject][ordered]@{
            name = $name; role = $role; container_port = $c.Port; classid = "1:$($c.Minor)"
            minor = $c.Minor; up_kbps = $up; down_kbps = $down
        })
    }
    & $add 'viewer' 'viewer' $ViewerUpKbps $ViewerDownKbps
    & $add 'source_a' 'source' $SourceUpKbps $SourceDownKbps
    if ($Sources -eq 2) { & $add 'source_b' 'source' $SourceUpKbps $SourceDownKbps }
    if ($Viewers -eq 2) { & $add 'viewer_b' 'viewer' $ViewerUpKbps $ViewerDownKbps }
    [pscustomobject][ordered]@{
        sources = $Sources
        viewers = $Viewers
        server_upload_kbps = $ServerUploadKbps
        delay_ms_per_leg = $DelayMsPerLeg
        queue_limit_packets = $QueueLimitPackets
        shaper_image = $ShaperImage
        listen_port = $script:NativeLinkListenPort
        members = $members.ToArray()
    }
}

# '-p' arguments for `docker run`; ports must be published at container creation.
function Get-NativeLinkPublishArgs {
    param([Parameter(Mandatory)]$Plan)
    foreach ($m in $Plan.members) { '-p'; "127.0.0.1::$($m.container_port)/tcp" }
}

# Hashtable name -> '127.0.0.1:<host port>' for every class in the plan.
function Get-NativeLinkAddresses {
    param([Parameter(Mandatory)]$Plan, [Parameter(Mandatory)][string]$Container)
    $map = [ordered]@{}
    foreach ($m in $Plan.members) {
        $lines = & docker port $Container "$($m.container_port)/tcp"
        if ($LASTEXITCODE -ne 0) { throw "docker port failed for $($m.name)" }
        $v4 = @($lines | ForEach-Object { "$_".Trim() } | Where-Object { $_ -match '^127\.0\.0\.1:\d+$' } | Select-Object -First 1)
        if ($v4.Count -ne 1) { throw "Container port $($m.container_port) for $($m.name) is not published on 127.0.0.1" }
        $map[$m.name] = $v4[0]
    }
    $distinct = @($map.Values | Select-Object -Unique)
    if ($distinct.Count -ne $map.Count) { throw 'Member classes share a published host port' }
    $map
}

# Copy a private member credential, replacing only `address`. pin, invite_hash,
# session and transport (and any future field) are kept byte-for-value, so the
# clone is the same signed-in member reached over a different port.
function New-NativeLinkCredential {
    param(
        [Parameter(Mandatory)][string]$Source,
        [Parameter(Mandatory)][ValidatePattern('^127\.0\.0\.1:\d{1,5}$')][string]$Address,
        [Parameter(Mandatory)][string]$Destination
    )
    if (Test-Path -LiteralPath $Destination) { throw "Credential clone already exists at $Destination" }
    $srcFull = (Resolve-Path -LiteralPath $Source).Path
    $dstFull = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)
    # Clones stay next to the original so they share its private scratch directory.
    if ((Split-Path -Parent $srcFull) -ne (Split-Path -Parent $dstFull)) { throw 'Credential clone must live beside its source' }
    $login = [IO.File]::ReadAllText($srcFull) | ConvertFrom-Json
    foreach ($field in 'address','pin','invite_hash','session') {
        if ($null -eq $login.PSObject.Properties[$field] -or [string]::IsNullOrEmpty([string]$login.$field)) {
            throw "Member credential lacks $field"
        }
    }
    $before = [ordered]@{}
    foreach ($p in $login.PSObject.Properties) { if ($p.Name -ne 'address') { $before[$p.Name] = ($p.Value | ConvertTo-Json -Compress -Depth 4) } }
    $login.address = $Address
    $json = $login | ConvertTo-Json -Compress -Depth 4
    $check = $json | ConvertFrom-Json
    foreach ($k in $before.Keys) {
        if (($check.$k | ConvertTo-Json -Compress -Depth 4) -ne $before[$k]) { throw "Credential clone changed $k" }
    }
    if ($check.address -ne $Address) { throw 'Credential clone address mismatch' }
    $stream = [IO.File]::Open($dstFull, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try {
        $bytes = [Text.UTF8Encoding]::new($false).GetBytes($json)
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush($true)
    } finally { $stream.Dispose() }
    $dstFull
}

function Invoke-NativeLinkShaper {
    param([Parameter(Mandatory)]$Plan, [Parameter(Mandatory)][string]$Container, [Parameter(Mandatory)][string]$Command)
    $lines = & docker run --rm --network "container:$Container" --cap-add NET_ADMIN $Plan.shaper_image $Command
    if ($LASTEXITCODE -ne 0) { throw "Link shaper command failed ($LASTEXITCODE)" }
    $lines
}

function NativeLinkBurstBytes([int]$kbps) {
    # About 4 ms at the class rate, never below two full-size frames.
    [math]::Max(3028, [int]([long]$kbps * 1000 / 8 * 0.004))
}

# Shell commands (for review/logging) that Install-NativeLink runs in-namespace.
function Get-NativeLinkSetupCommands {
    param([Parameter(Mandatory)]$Plan)
    $d = $Plan.delay_ms_per_leg
    $lim = $Plan.queue_limit_packets
    $def = $script:NativeLinkDefaultMinor
    $cmds = [Collections.Generic.List[string]]::new()
    # Offloads off so HTB and the byte counters see wire-sized segments.
    $cmds.Add('ip link add noise-up type ifb')
    $cmds.Add('ip link set noise-up up')
    $cmds.Add('ethtool -K eth0 tso off gso off gro off')
    $cmds.Add('ethtool -K noise-up tso off gso off gro off')
    # Namespace-local port redirect; counters prove each extra port was used.
    $cmds.Add('nft add table ip noise_link')
    $cmds.Add("nft 'add chain ip noise_link pre { type nat hook prerouting priority -100 ; }'")
    foreach ($m in $Plan.members | Where-Object { $_.container_port -ne $Plan.listen_port }) {
        $cmds.Add("nft add rule ip noise_link pre iifname eth0 tcp dport $($m.container_port) counter redirect to :$($Plan.listen_port)")
    }
    # Every IPv4 packet entering eth0 goes through the uplink ifb.
    $cmds.Add('tc qdisc add dev eth0 handle ffff: ingress')
    $cmds.Add('tc filter add dev eth0 parent ffff: protocol ip prio 1 u32 match u32 0 0 action mirred egress redirect dev noise-up')
    foreach ($leg in @(
        @{ Dev = 'noise-up'; Key = 'dport'; Rate = 'up_kbps' },
        @{ Dev = 'eth0'; Key = 'sport'; Rate = 'down_kbps' }
    )) {
        $dev = $leg.Dev
        $cmds.Add("tc qdisc replace dev $dev root handle 1: htb default $def r2q 100")
        $parent = '1:'
        $defaultRate = '1gbit'
        $defaultCeil = '1gbit'
        if ($dev -eq 'eth0') {
            $total = $Plan.server_upload_kbps
            $burst = NativeLinkBurstBytes $total
            $cmds.Add("tc class add dev eth0 parent 1: classid 1:1 htb rate ${total}kbit ceil ${total}kbit burst $burst cburst $burst quantum 1514")
            $parent = '1:1'
            $defaultRate = '64kbit'
            $defaultCeil = "${total}kbit"
        }
        $cmds.Add("tc class add dev $dev parent $parent classid 1:$def htb rate $defaultRate ceil $defaultCeil quantum 1514")
        $cmds.Add("tc qdisc add dev $dev parent 1:$def handle ${def}: netem delay ${d}ms limit $lim")
        foreach ($m in $Plan.members) {
            $rate = [int]$m.($leg.Rate)
            $burst = NativeLinkBurstBytes $rate
            $minor = $m.minor
            $reserved = $rate
            if ($dev -eq 'eth0') {
                $reserved = [math]::Min($rate, [math]::Floor(($total - 64) / $Plan.members.Count))
            }
            $cmds.Add("tc class add dev $dev parent $parent classid 1:$minor htb rate ${reserved}kbit ceil ${rate}kbit burst $burst cburst $burst quantum 1514")
            $cmds.Add("tc qdisc add dev $dev parent 1:$minor handle ${minor}: netem delay ${d}ms limit $lim")
            $cmds.Add("tc filter add dev $dev parent 1: protocol ip prio 1 u32 match ip protocol 6 0xff match ip $($leg.Key) $($m.container_port) 0xffff flowid 1:$minor")
        }
    }
    $cmds.ToArray()
}

# Apply in the relay's namespace, then verify the structure. Call before any
# client connects. Throws (fail closed) if anything is missing.
function Install-NativeLink {
    param([Parameter(Mandatory)]$Plan, [Parameter(Mandatory)][string]$Container)
    $state = (& docker inspect --format '{{.State.Running}}' $Container) -join ''
    if ($LASTEXITCODE -ne 0 -or $state.Trim() -ne 'true') { throw "Relay container $Container is not running" }
    & docker image inspect $Plan.shaper_image *> $null
    if ($LASTEXITCODE -ne 0) { throw "Shaper image $($Plan.shaper_image) is missing; build it with: docker build --target shaper -t $($Plan.shaper_image) ." }
    Invoke-NativeLinkShaper $Plan $Container 'command -v nft >/dev/null && command -v tc >/dev/null && command -v ethtool >/dev/null' | Out-Null
    Invoke-NativeLinkShaper $Plan $Container ((Get-NativeLinkSetupCommands $Plan) -join ' && ') | Out-Null
    $snap = Get-NativeLinkCounters $Plan $Container
    foreach ($dir in 'up','down') {
        foreach ($m in $Plan.members) {
            $c = $snap.$dir[$m.name]
            if ($null -eq $c) { throw "Missing $dir class $($m.classid) for $($m.name)" }
            if ($c.ceil_kbps -ne [int]$m.("${dir}_kbps")) { throw "Unexpected $dir cap on class $($m.classid)" }
            $expectedParent = if ($dir -eq 'down') { '1:1' } else { 'root' }
            $reserved = $c.ceil_kbps
            if ($dir -eq 'down') { $reserved = [math]::Min($reserved, [math]::Floor(($Plan.server_upload_kbps-64)/$Plan.members.Count)) }
            if ($c.parent -ne $expectedParent -or $c.rate_kbps -ne $reserved) { throw "Unexpected $dir class $($m.classid) parent $($c.parent) or reserved rate $($c.rate_kbps)" }
        }
        if ($snap.filters[$dir] -lt $Plan.members.Count) { throw "Only $($snap.filters[$dir]) $dir port filters installed" }
    }
    foreach ($m in $Plan.members | Where-Object { $_.container_port -ne $Plan.listen_port }) {
        if ($null -eq $snap.redirects[[string]$m.container_port]) { throw "Missing port redirect for $($m.name)" }
    }
    $snap
}

# tc -j places counters either under "stats" or at the top level depending on
# iproute2 version; read both without throwing.
function Get-NativeLinkStat($obj, [string]$key) {
    $s = $obj.PSObject.Properties['stats']
    if ($s -and $null -ne $s.Value -and $s.Value.PSObject.Properties[$key]) { return [long]$s.Value.$key }
    if ($obj.PSObject.Properties[$key]) { return [long]$obj.$key }
    $null
}

function Read-NativeLinkClasses([string]$text) {
    # The Debian shaper's tc emits plain text for HTB classes even with -j.
    $scale = @{ bit = 0.001; Kbit = 1; Mbit = 1000; Gbit = 1000000 }
    foreach ($block in ($text.Trim() -split '(?m)(?=^class )')) {
        if (!$block.Trim()) { continue }
        if ($block -notmatch '(?m)^class htb 1:(\d+) .*?\brate ([\d.]+)([KMG]?bit) ceil ([\d.]+)([KMG]?bit)\b') { throw "Unexpected HTB class header: $block" }
        $minor = $Matches[1]
        $rate = [double]::Parse($Matches[2], [Globalization.CultureInfo]::InvariantCulture) * $scale[$Matches[3]]
        $ceil = [double]::Parse($Matches[4], [Globalization.CultureInfo]::InvariantCulture) * $scale[$Matches[5]]
        if ($block -notmatch '(?m)^class htb \S+ (root|parent (\S+))') { throw "Missing HTB class parent" }
        $parent = if ($Matches[1] -eq 'root') { 'root' } else { $Matches[2] }
        if ($block -notmatch 'Sent (\d+) bytes (\d+) pkt \(dropped (\d+), overlimits (\d+)') { throw "Missing HTB counters for class 1:$minor" }
        [pscustomobject]@{ minor = $minor; parent = $parent; rate_kbps = [int][math]::Round($rate); ceil_kbps = [int][math]::Round($ceil); bytes = [long]$Matches[1]
            packets = [long]$Matches[2]; drops = [long]$Matches[3]; overlimits = [long]$Matches[4] }
    }
}

# One snapshot of per-class HTB, leaf netem, filter and redirect counters.
function Get-NativeLinkCounters {
    param([Parameter(Mandatory)]$Plan, [Parameter(Mandatory)][string]$Container)
    $sep = '@@noise-link@@'
    $text = (Invoke-NativeLinkShaper $Plan $Container (@(
        'date +%s%N', "echo $sep",
        'tc -s class show dev noise-up', "echo $sep",
        'tc -s class show dev eth0', "echo $sep",
        'tc -s -j qdisc show dev noise-up', "echo $sep",
        'tc -s -j qdisc show dev eth0', "echo $sep",
        'tc filter show dev noise-up parent 1:', "echo $sep",
        'tc filter show dev eth0 parent 1:', "echo $sep",
        'nft list chain ip noise_link pre', "echo $sep", 'date +%s%N'
    ) -join ' && ')) -join "`n"
    $parts = $text -split [regex]::Escape($sep)
    if ($parts.Count -ne 9) { throw 'Unexpected link counter output' }
    $sampleBegin = [long]$parts[0].Trim(); $sampleEnd = [long]$parts[8].Trim()
    $parts = $parts[1..7]
    $byMinor = @{}
    foreach ($m in $Plan.members) { $byMinor[[string]$m.minor] = $m.name }
    $byMinor[[string]$script:NativeLinkDefaultMinor] = 'unclassified'
    $byMinor['1'] = 'server_upload'
    $result = [ordered]@{ taken_at = [DateTimeOffset]::UtcNow.ToString('o')
        namespace_sample_mid_us = [long](($sampleBegin / 2 + $sampleEnd / 2) / 1000)
        namespace_sample_uncertainty_us = [long][math]::Ceiling(($sampleEnd-$sampleBegin)/2000)
        up = [ordered]@{}; down = [ordered]@{}; filters = @{}; redirects = [ordered]@{} }
    foreach ($leg in @(@{ Dir = 'up'; Cls = 0; Q = 2; F = 4 }, @{ Dir = 'down'; Cls = 1; Q = 3; F = 5 })) {
        $classes = @(Read-NativeLinkClasses $parts[$leg.Cls])
        $qdiscs = @($parts[$leg.Q].Trim() | ConvertFrom-Json)
        foreach ($c in $classes) {
            $minor = $c.minor
            $name = $byMinor[$minor]
            if ($null -eq $name) { continue }
            $leaf = $qdiscs | Where-Object { $_.kind -eq 'netem' -and "$($_.parent)" -eq "1:$minor" } | Select-Object -First 1
            $result[$leg.Dir][$name] = [ordered]@{
                classid = "1:$minor"
                parent = $c.parent
                rate_kbps = $c.rate_kbps
                ceil_kbps = $c.ceil_kbps
                bytes = Get-NativeLinkStat $c 'bytes'
                packets = Get-NativeLinkStat $c 'packets'
                drops = Get-NativeLinkStat $c 'drops'
                overlimits = Get-NativeLinkStat $c 'overlimits'
                leaf_drops = if ($leaf) { Get-NativeLinkStat $leaf 'drops' } else { $null }
                leaf_backlog_bytes = if ($leaf) { Get-NativeLinkStat $leaf 'backlog' } else { $null }
            }
        }
        $result.filters[$leg.Dir] = ([regex]::Matches($parts[$leg.F], 'flowid 1:(\d+)')).Count
    }
    foreach ($r in [regex]::Matches($parts[6], 'tcp dport (\d+) counter packets (\d+) bytes (\d+)')) {
        $result.redirects[$r.Groups[1].Value] = [ordered]@{ packets = [long]$r.Groups[2].Value; bytes = [long]$r.Groups[3].Value }
    }
    [pscustomobject]$result
}

# Delta between snapshots plus fail-closed checks. OfferedKbps maps source
# class name -> the bitrate that publisher was asked to send (e.g. Mbps*1000);
# optionally SenderBytes maps the same names -> encoded_bytes_with_headers from
# live_sender_stats while the benchmark's viewers were subscribed.
function Test-NativeLinkTraffic {
    param(
        [Parameter(Mandatory)]$Plan,
        [Parameter(Mandatory)]$Before,
        [Parameter(Mandatory)]$After,
        [Parameter(Mandatory)][double]$SampleSeconds,
        [Parameter(Mandatory)][hashtable]$OfferedKbps,
        [hashtable]$SenderBytes,
        # Each source class must carry at least this share of its offered rate.
        [ValidateRange(0.05,1.0)][double]$MinOfferedShare = 0.5,
        # Unclassified traffic allowed in the window, in bytes per direction.
        [long]$MaxUnclassifiedBytes = 262144
    )
    $failures = [Collections.Generic.List[string]]::new()
    $interval = ($After.namespace_sample_mid_us - $Before.namespace_sample_mid_us) / 1e6
    if ($interval -le 0 -or $SampleSeconds -le 0) { throw 'Invalid duration for link counters' }
    $diag = [ordered]@{ sample_seconds = $SampleSeconds; counter_interval_seconds = $interval
        counter_endpoint_uncertainty_us = @($Before.namespace_sample_uncertainty_us,$After.namespace_sample_uncertainty_us)
        delay_ms_per_leg = $Plan.delay_ms_per_leg; classes = [ordered]@{}; redirects = [ordered]@{} }
    foreach ($m in $Plan.members) {
        $row = [ordered]@{ role = $m.role; container_port = $m.container_port; classid = $m.classid }
        foreach ($dir in 'up','down') {
            $a = $Before.$dir[$m.name]; $b = $After.$dir[$m.name]
            if ($null -eq $a -or $null -eq $b) { $failures.Add("$($m.name) $dir class missing"); continue }
            $bytes = $b.bytes - $a.bytes
            $kbps = [math]::Round($bytes * 8 / 1000 / $interval, 1)
            $row[$dir] = [ordered]@{
                cap_kbps = $b.ceil_kbps; bytes = $bytes; packets = $b.packets - $a.packets; mean_kbps = $kbps
                bytes_per_media_second = [math]::Round($bytes / $SampleSeconds)
                kbps_per_media_second = [math]::Round($bytes * 8 / 1000 / $SampleSeconds, 1)
                utilisation = if ($b.ceil_kbps) { [math]::Round($kbps / $b.ceil_kbps, 3) } else { $null }
                htb_drops = $b.drops - $a.drops; overlimits = $b.overlimits - $a.overlimits
                leaf_drops = if ($null -ne $b.leaf_drops -and $null -ne $a.leaf_drops) { $b.leaf_drops - $a.leaf_drops } else { $null }
            }
            if ($b.ceil_kbps -ne [int]$m.("${dir}_kbps")) { $failures.Add("$($m.name) $dir cap changed to $($b.ceil_kbps) kbit") }
        }
        if ($m.role -eq 'source' -and $row.Contains('up')) {
            $offered = $OfferedKbps[$m.name]
            if ($null -eq $offered) { $failures.Add("No offered rate given for $($m.name)") }
            else {
                $row.up.offered_kbps = $offered
                $row.up.carried_share_of_offered = if ($offered) { [math]::Round($row.up.kbps_per_media_second / $offered, 3) } else { $null }
                $need = [math]::Min([double]$offered, [double]$m.up_kbps) * $MinOfferedShare
                if ($row.up.bytes -lt $need * $SampleSeconds * 1000 / 8) {
                    $failures.Add("$($m.name) uplink carried fewer bytes than $MinOfferedShare of the expected media payload")
                }
            }
            if ($SenderBytes -and $null -ne $SenderBytes[$m.name]) {
                $sb = [long]$SenderBytes[$m.name]
                $row.up.sender_encoded_bytes = $sb
                # Includes framing, audio and ACKs. A shortfall may reflect local
                # sender drops, so this tests byte coverage, not lossless delivery.
                $row.up.class_bytes_over_sender_bytes = if ($sb) { [math]::Round($row.up.bytes / $sb, 3) } else { $null }
                if ($sb -le 0 -or $row.up.bytes -lt $sb) { $failures.Add("$($m.name) uplink bytes do not cover the reported encoder output") }
            } elseif ($SenderBytes) {
                $failures.Add("Missing encoder byte count for $($m.name)")
            }
        }
        if ($m.role -eq 'viewer' -and $row.Contains('down') -and $row.down.bytes -le 0) {
            $failures.Add("$($m.name) downlink carried no traffic")
        }
        if ($m.container_port -ne $Plan.listen_port) {
            $key = [string]$m.container_port
            $ra = $Before.redirects[$key]; $rb = $After.redirects[$key]
            if ($null -eq $rb) { $failures.Add("Redirect for port $key missing") }
            else {
                $diag.redirects[$m.name] = [ordered]@{ port = $m.container_port; packets_total = $rb.packets; packets_in_window = $rb.packets - $(if ($ra) { $ra.packets } else { 0 }) }
                # nat rules count only each connection's first packet, so require
                # at least one connection through this port since installation.
                if ($rb.packets -lt 1) { $failures.Add("No connection used $($m.name) port $key") }
            }
        }
        $diag.classes[$m.name] = $row
    }
    foreach ($dir in 'up','down') {
        $a = $Before.$dir['unclassified']; $b = $After.$dir['unclassified']
        if ($null -eq $a -or $null -eq $b) { $failures.Add("Unclassified $dir class missing"); continue }
        $bytes = $b.bytes - $a.bytes
        $diag["unclassified_${dir}_bytes"] = $bytes
        if ($bytes -gt $MaxUnclassifiedBytes) { $failures.Add("$bytes unclassified $dir bytes bypassed the per-member caps") }
    }
    $sourcesWithTraffic = @($Plan.members | Where-Object { $_.role -eq 'source' -and $diag.classes[$_.name].Contains('up') -and $diag.classes[$_.name].up.bytes -gt 0 })
    if ($sourcesWithTraffic.Count -ne $Plan.sources) { $failures.Add("Only $($sourcesWithTraffic.Count) of $($Plan.sources) source uplinks carried traffic") }
    $serverBefore = $Before.down['server_upload']
    $serverAfter = $After.down['server_upload']
    if ($null -eq $serverBefore -or $serverAfter.ceil_kbps -ne $Plan.server_upload_kbps) {
        $failures.Add('Missing or incorrect shared server upload cap')
    } else {
        $serverBytes = $serverAfter.bytes - $serverBefore.bytes
        $diag.server_upload = [ordered]@{
            cap_kbps = $serverAfter.ceil_kbps; bytes = $serverBytes
            mean_kbps = [math]::Round($serverBytes * 8 / 1000 / $interval, 1)
            packets = $serverAfter.packets - $serverBefore.packets
            drops = $serverAfter.drops - $serverBefore.drops
            overlimits = $serverAfter.overlimits - $serverBefore.overlimits
        }
        if ($serverBytes -le 0) { $failures.Add('Shared server upload class carried no traffic') }
    }
    $diag.failures = $failures.ToArray()
    $diag.ok = $failures.Count -eq 0
    [pscustomobject]$diag
}

# One line per class and direction, for the console.
function Format-NativeLinkDiagnostics {
    param([Parameter(Mandatory)]$Diagnostics)
    foreach ($name in $Diagnostics.classes.Keys) {
        $row = $Diagnostics.classes[$name]
        foreach ($dir in 'up','down') {
            if (!$row.Contains($dir)) { continue }
            $r = $row[$dir]
            $extra = if ($r.Contains('offered_kbps')) { " offered=$($r.offered_kbps) share=$($r.carried_share_of_offered)" } else { '' }
            '{0,-9} {1,-4} port={2} cap={3}k mean={4}k util={5} bytes={6} pkts={7} drops={8}/{9}{10}' -f $name, $dir, $row.container_port, $r.cap_kbps, $r.mean_kbps, $r.utilisation, $r.bytes, $r.packets, $r.htb_drops, $r.leaf_drops, $extra
        }
    }
    "unclassified up=$($Diagnostics.unclassified_up_bytes)B down=$($Diagnostics.unclassified_down_bytes)B ok=$($Diagnostics.ok)"
    foreach ($f in $Diagnostics.failures) { "FAIL: $f" }
}
