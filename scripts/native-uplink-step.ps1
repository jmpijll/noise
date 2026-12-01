# Isolated change of sender A's existing HTB class in the relay namespace.
# Watch, the second sender and the audio sessions stay connected throughout.
function Wait-TrialShaper($session, $expected) {
    $reply = $session.StandardOutput.ReadLineAsync()
    if (!$reply.Wait(5000) -or $reply.Result -ne $expected) { throw 'No valid acknowledgement from the trial shaper.' }
}

function Set-TrialUplink($plan, $session, [int]$rate) {
    $member = @($plan.members | Where-Object name -eq 'source_a')[0]
    if (!$member -or $member.classid -notmatch '^1:[0-9]+$' -or $rate -lt 64 -or $rate -gt $member.up_kbps) { throw 'Invalid source uplink step.' }
    $burst = NativeLinkBurstBytes $rate
    $begin = [Diagnostics.Stopwatch]::GetTimestamp()
    $session.StandardInput.WriteLine("tc class change dev noise-up parent 1: classid $($member.classid) htb rate ${rate}kbit ceil ${rate}kbit burst $burst cburst $burst quantum 1514 && echo applied")
    $session.StandardInput.Flush()
    Wait-TrialShaper $session 'applied'
    $end = [Diagnostics.Stopwatch]::GetTimestamp()
    $us = 1e6 / [Diagnostics.Stopwatch]::Frequency
    [pscustomobject]@{earliest_us=[long][math]::Floor($begin*$us); latest_us=[long][math]::Ceiling($end*$us); cap_kbps=$rate}
}

function Read-UplinkPhase($plan, $container, $label, $expectedCap) {
    $before = Get-AllocationSnapshot $plan $container
    Start-Sleep -Seconds 6
    $after = Get-AllocationSnapshot $plan $container
    $sec = ($after.counters.namespace_sample_mid_us - $before.counters.namespace_sample_mid_us) / 1e6
    $lanes = [ordered]@{}
    foreach ($name in 'source_a','source_b','viewer','server_upload') {
        $dir = if ($name -like 'source_*') { 'up' } else { 'down' }
        $a = $before.counters.$dir[$name]; $b = $after.counters.$dir[$name]
        $nominal = if ($name -eq 'source_a') { $expectedCap } elseif ($name -eq 'server_upload') { $plan.server_upload_kbps } else { ($plan.members | Where-Object name -eq $name).("${dir}_kbps") }
        if ($a.ceil_kbps -ne $nominal -or $b.ceil_kbps -ne $nominal) { throw "Unexpected $name link cap during $label." }
        $bytes = $b.bytes-$a.bytes
        $lanes[$name] = [ordered]@{ cap_kbps=$nominal; bytes=$bytes; wire_kbps=[math]::Round(8*$bytes/1000/$sec)
            drops=$b.drops-$a.drops; overlimits=$b.overlimits-$a.overlimits; backlog_at_snapshots=@($a.leaf_backlog_bytes,$b.leaf_backlog_bytes) }
    }
    [pscustomobject]@{name=$label; counter_seconds=$sec; start_us=$before.time_us+$before.uncertainty_us
        end_us=$after.time_us-$after.uncertainty_us; classes=$lanes}
}

function Invoke-UplinkStep($codecPath, $watchArgs, $root, $plan, $container, $seconds) {
    $shaper = & docker run -d --rm --network "container:$container" --cap-add NET_ADMIN --entrypoint sleep $plan.shaper_image ($seconds+90)
    if ($LASTEXITCODE -or "$shaper" -notmatch '^[0-9a-f]{64}$') { throw 'Could not start the trial link shaper.' }
    $viewer = $null
    $session = $null
    $normal = ($plan.members | Where-Object name -eq 'source_a').up_kbps
    try {
        $info = [Diagnostics.ProcessStartInfo]::new('docker')
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardInput = $info.RedirectStandardOutput = $true
        foreach ($arg in @('exec','-i',$shaper,'sh','-eu')) { $info.ArgumentList.Add($arg) }
        $session = [Diagnostics.Process]::Start($info)
        $session.StandardInput.NewLine = "`n"
        $session.StandardInput.WriteLine('echo ready')
        $session.StandardInput.Flush()
        Wait-TrialShaper $session 'ready'
        $viewer = Start-AllocationViewer $codecPath $watchArgs $root
        Start-Sleep -Seconds 3
        $first = Read-UplinkPhase $plan $container 'before_reduction' $normal
        $reduction = Set-TrialUplink $plan $session 30000
        Start-Sleep -Seconds 4
        $limited = Read-UplinkPhase $plan $container 'constrained' 30000
        $restore = Set-TrialUplink $plan $session $normal
        Start-Sleep -Seconds 6
        $restored = Read-UplinkPhase $plan $container 'restored' $normal
        if (!$viewer.process.WaitForExit(($seconds+20)*1000)) { throw 'Viewer timed out during uplink step.' }
        if (!$viewer.output.Result) { throw "Viewer ended without a report. $($viewer.error.Result)" }
        [pscustomobject]@{primary_json=$viewer.output.Result; primary_exit=$viewer.process.ExitCode
            changes=@($reduction,$restore); phases=@($first,$limited,$restored)}
    } finally {
        if ($viewer) {
            if (!$viewer.process.HasExited) { $viewer.process.Kill($true); $null=$viewer.process.WaitForExit(3000) }
            $viewer.process.Dispose()
        }
        if ($session) {
            $session.StandardInput.Close()
            if (!$session.WaitForExit(2000)) { $session.Kill($true) }
            $session.Dispose()
        }
        & docker stop -t 0 $shaper | Out-Null
    }
}

function Complete-UplinkStep($result, $report, $root) {
    $transitions = for ($i=0; $i -lt $result.changes.Count; $i++) {
        $change = $result.changes[$i]
        $name = @('cap_falls','cap_returns')[$i]
        [pscustomobject]@{name=$name; start_us=$change.earliest_us; end_us=$change.latest_us+2000000}
    }
    foreach ($phase in @($result.phases) + @($transitions)) {
        $tiles = foreach ($track in 21,22) {
            $path = Join-Path $root "source-$track"
            $source = Get-Content -Raw "$path.json" | ConvertFrom-Json
            $presents = Get-Content -Raw "$path.presents.json" | ConvertFrom-Json
            $view = Get-Content -Raw "$path.view.json" | ConvertFrom-Json
            $composed = Get-Content -Raw "$path.composed.json" | ConvertFrom-Json -NoEnumerate
            $capture = [pscustomobject]@{watch_us=$view.watch_us; samples=@(foreach ($e in $composed[1]) { [pscustomobject]@{id=$e[0]; pixel_us=$e[2]} })}
            $media = ($report.tracks | Where-Object track -eq $track).received_media
            $score = Get-AllocationVideoScore $phase $presents $source.epoch_us $capture ($source.uncertainty_us+$composed[0]+2) $media
            [pscustomobject]@{track=$track; viewer_capture=$score}
        }
        $phase | Add-Member -NotePropertyName tiles -NotePropertyValue @($tiles)
        $firstView = Get-Content -Raw (Join-Path $root 'source-21.view.json') | ConvertFrom-Json
        $phase | Add-Member -NotePropertyName voice -NotePropertyValue @(Get-AllocationVoiceScore $phase $report $firstView.watch_us)
    }
    $first,$cut,$last = $result.phases
    $playable = @($result.phases | Where-Object {
        @($_.tiles | Where-Object { !$_.viewer_capture.deadline_met -or $_.viewer_capture.max_gap_us -gt 100000 }).Count -or
        @($_.voice | Where-Object { !$_.deadline_met }).Count
    }).Count -eq 0
    $rateRecovered = $last.tiles[0].viewer_capture.received_av1_kbps -ge 0.85*$first.tiles[0].viewer_capture.received_av1_kbps
    $offerRecovered = $last.tiles[0].viewer_capture.received_av1_kbps -ge 0.85*50000
    foreach ($phase in $result.phases) {
        foreach ($tile in $phase.tiles) {
            $lane = if ($tile.track -eq 21) { 'source_a' } else { 'source_b' }
            $tile | Add-Member -NotePropertyName media_share_of_offer -NotePropertyValue ([math]::Round($tile.viewer_capture.received_av1_kbps / 50000, 4))
            $tile | Add-Member -NotePropertyName media_share_of_wire_cap -NotePropertyValue ([math]::Round($tile.viewer_capture.received_av1_kbps / $phase.classes[$lane].cap_kbps, 4))
        }
    }
    $continuity = @($transitions | Where-Object {
        @($_.tiles | Where-Object { $_.viewer_capture.max_gap_us -gt 250000 }).Count -or
        @($_.voice | Where-Object { !$_.deadline_met }).Count
    }).Count -eq 0
    $transitionDeadlines = $continuity -and (@($transitions | Where-Object {
        @($_.tiles | Where-Object { !$_.viewer_capture.deadline_met }).Count
    }).Count -eq 0)
    [pscustomobject]@{changes=$result.changes; phases=$result.phases; transitions=@($transitions); all_phases_playable=$playable
        transition_continuity_met=$continuity; transition_deadlines_met=$transitionDeadlines
        restored_to_85pct_of_before=$rateRecovered; restored_to_85pct_of_offer=$offerRecovered
        checkpoint_met=($playable -and $transitionDeadlines -and $offerRecovered)}
}
