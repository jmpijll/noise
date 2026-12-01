# Helpers for test-native-playback.ps1 -AllocationStep. Both viewers use the
# signed-in native client. Only numeric timing ledgers leave their scratch dirs.
function Start-AllocationViewer($codecPath, $arguments, $clockDir) {
    $info = [Diagnostics.ProcessStartInfo]::new($codecPath)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.Environment['NOISE_PROBE_LOCAL_CLOCK_DIR'] = $clockDir
    $info.Environment['NOISE_PROBE_AUDIO_PHASES'] = '1'
    if ('--voice-peer' -notin $arguments) { $null = $info.Environment.Remove('NOISE_PROBE_RESOURCE_SOURCE_PIDS') }
    foreach ($arg in $arguments) { $info.ArgumentList.Add([string]$arg) }
    $proc = [Diagnostics.Process]::Start($info)
    @{ process=$proc; output=$proc.StandardOutput.ReadToEndAsync(); error=$proc.StandardError.ReadToEndAsync() }
}

function Read-ManualGrant($login, $track=21) {
    $presence = CallMember $login @{area='presence'; command=@{channel=2}}
    @($presence.tracks | Where-Object track -eq $track)[0].allocation
}

function Wait-ManualGrant($login, $expected, $viewer, $track=21) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ($viewer.process.HasExited) { throw "Viewer exited before the $expected kbps grant. $($viewer.error.Result)" }
        $grant = Read-ManualGrant $login $track
        if ($grant.requested_kbps -eq 50000 -and $grant.effective_kbps -eq $expected) { return $grant }
        Start-Sleep -Milliseconds 100
    } while ($timer.Elapsed.TotalSeconds -lt 6)
    throw "The host did not grant $expected kbps against a 50000 kbps source request."
}

function Get-AllocationSnapshot($plan, $container) {
    $begin = [Diagnostics.Stopwatch]::GetTimestamp()
    $c = Get-NativeLinkCounters $plan $container
    $end = [Diagnostics.Stopwatch]::GetTimestamp()
    $us = 1e6 / [Diagnostics.Stopwatch]::Frequency
    @{ time_us=[long](($begin/2 + $end/2) * $us); uncertainty_us=[long][math]::Ceiling(($end-$begin)*$us/2); counters=$c }
}

function Measure-GrantPhase($phase, $grantKbps, $login, $plan, $container, $viewer, $secondSource, $secondKbps, $phaseSeconds=4) {
    $grant = Wait-ManualGrant $login $grantKbps $viewer
    if ($secondSource) { $null = Wait-ManualGrant $secondSource $secondKbps $viewer 22 }
    # The sender polls the allocator every 250 ms. Count transport bytes only
    # after the control change has had at least two polls to reach the encoder.
    Start-Sleep -Milliseconds 550
    $before = Get-AllocationSnapshot $plan $container
    Start-Sleep -Seconds $phaseSeconds
    $after = Get-AllocationSnapshot $plan $container
    $lastGrant = Read-ManualGrant $login
    if ($lastGrant.requested_kbps -ne 50000 -or $lastGrant.effective_kbps -ne $grantKbps) {
        throw "Allocation changed during $phase."
    }
    $sec = ($after.counters.namespace_sample_mid_us - $before.counters.namespace_sample_mid_us) / 1e6
    $kbps = [ordered]@{}
    $classBytes = [ordered]@{}
    $queueActivity = [ordered]@{}
    $lanes = @('source_a','viewer','viewer_b','server_upload')
    if ($secondSource) { $lanes += 'source_b' }
    foreach ($lane in $lanes) {
        $direction = if ($lane -like 'source_*') {'up'} else {'down'}
        $bytes = $after.counters.$direction[$lane].bytes - $before.counters.$direction[$lane].bytes
        $classBytes[$lane] = $bytes
        $kbps[$lane] = [math]::Round(8 * $bytes / 1000 / $sec)
        $a = $before.counters.$direction[$lane]
        $b = $after.counters.$direction[$lane]
        $queueActivity[$lane] = [ordered]@{ htb_overlimits=$b.overlimits-$a.overlimits; htb_drops=$b.drops-$a.drops
            leaf_drops=$(if ($null -ne $b.leaf_drops -and $null -ne $a.leaf_drops) { $b.leaf_drops-$a.leaf_drops })
            backlog_bytes_at_snapshots=@($a.leaf_backlog_bytes,$b.leaf_backlog_bytes) }
    }
    # The HTB token bucket can release one 4 ms burst at the start of the
    # interval. Class reads themselves are bracketed inside the namespace.
    $readError = ($before.counters.namespace_sample_uncertainty_us + $after.counters.namespace_sample_uncertainty_us) / 1e6
    $ceiling = [math]::Ceiling($plan.server_upload_kbps * (1 + (0.004 + $readError)/$sec))
    $grants = @($lastGrant)
    if ($secondSource) {
        $endGrant = Read-ManualGrant $secondSource 22
        if ($endGrant.requested_kbps -ne 50000 -or $endGrant.effective_kbps -ne $secondKbps) { throw "Second grant changed during $phase." }
        $grants += $endGrant
    }
    [pscustomobject]@{name=$phase; grants=$grants; requested_kbps=$grant.requested_kbps; effective_kbps=$grant.effective_kbps; limiting_reason=$grant.limiting_reason
        # Score only the interval definitely enclosed by both counter snapshots.
        start_us=$before.time_us+$before.uncertainty_us; end_us=$after.time_us-$after.uncertainty_us
        counter_interval_seconds=$sec; counter_boundary_uncertainty_us=@($before.uncertainty_us,$after.uncertainty_us)
        class_bytes=$classBytes; wire_kbps=$kbps; queue_activity=$queueActivity; egress_measurement_ceiling_kbps=$ceiling
        egress_cap_verified=($kbps.server_upload -le $ceiling) }
}

function Invoke-NativeAllocationStep($codecPath, $primaryArguments, $sourceLogin, $secondLogin, $plan, $container, $root, $seconds, $payloadKbps, $order, $sourceB) {
    $secondary = (New-Item -ItemType Directory (Join-Path $root 'late-viewer')).FullName
    Copy-Item -LiteralPath (Join-Path $root 'source-21.json') -Destination $secondary
    $phaseSeconds = if ($order -and $seconds -ge 60) { 10 } else { 4 }
    $lateSeconds = if ($phaseSeconds -eq 10) { 23 } else { 13 }
    $aloneA = 50000
    $aloneB = 0
    $shared = [math]::Floor($payloadKbps / 2)
    $lateTracks = @(21)
    if ($order) {
        $shared = [math]::Floor($payloadKbps / 3)
        if ($order -eq 'DualFirst') { $aloneA = $aloneB = [math]::Floor($payloadKbps / 2) } else { $lateTracks += 22 }
        if (22 -in $lateTracks) { Copy-Item -LiteralPath (Join-Path $root 'source-22.json') -Destination $secondary }
    }
    $first = $null
    $late = $null
    try {
        $first = Start-AllocationViewer $codecPath $primaryArguments $root
        $alone = Measure-GrantPhase 'first_viewer' $aloneA $sourceLogin $plan $container $first $sourceB $aloneB $phaseSeconds
        $lateArgs = @('watch-live',$secondLogin,'2',($lateTracks -join ','),[string]$lateSeconds)
        if ($order) { $lateArgs += @('--voice-peer',$sourceB,'--voice-tracks','8,9') }
        foreach ($flag in '--present-tiles','--observe-tiles') {
            if ($flag -in $primaryArguments) { $lateArgs += $flag }
        }
        $pace = [array]::IndexOf($primaryArguments, '--pace-ms')
        if ($pace -ge 0) { $lateArgs += @('--pace-ms',$primaryArguments[$pace+1]) }
        $late = Start-AllocationViewer $codecPath $lateArgs $secondary
        $split = Measure-GrantPhase 'shared' $shared $sourceLogin $plan $container $late $sourceB $shared $phaseSeconds
        if (!$late.process.WaitForExit(($lateSeconds+5)*1000)) { throw 'Late viewer timed out.' }
        if ($late.process.ExitCode -ne 0) { throw "Late viewer exited with $($late.process.ExitCode). $($late.error.Result)" }
        $restored = Measure-GrantPhase 'restored' $aloneA $sourceLogin $plan $container $first $sourceB $aloneB $phaseSeconds
        if (!$first.process.WaitForExit(($seconds+60)*1000)) { throw 'Primary viewer timed out.' }
        [pscustomobject]@{primary_json=$first.output.Result; primary_exit=$first.process.ExitCode
            secondary_report=($late.output.Result | ConvertFrom-Json); secondary_dir=$secondary
            late_tracks=$lateTracks; order=$order; payload_kbps=$payloadKbps; phases=@($alone,$split,$restored)}
    } finally {
        foreach ($v in @($late,$first)) {
            if ($v) {
                if (!$v.process.HasExited) { $v.process.Kill($true); $null=$v.process.WaitForExit(3000) }
                $v.process.Dispose()
            }
        }
    }
}

function Get-AllocationVideoScore($phase, $presents, $epoch, $view, $bound, $received) {
    $pixels = @{}
    foreach ($frame in $view.samples) { if ($null -ne $frame.pixel_us) { $pixels[[long]$frame.id] = [long]$frame.pixel_us } }
    $deltas = [Collections.Generic.List[long]]::new()
    $scheduled = 0
    foreach ($p in $presents) {
        $due = $epoch + $p.present_offset_us
        if ($due -lt $phase.start_us -or $due -ge $phase.end_us - 75000) { continue }
        $scheduled++
        if ($pixels.ContainsKey([long]$p.id) -and $pixels[[long]$p.id] -le $phase.end_us) {
            $deltas.Add($pixels[[long]$p.id] - $due + $bound)
        }
    }
    $deltas.Sort()
    $timely = @($deltas | Where-Object { $_ -le 75000 }).Count
    $rank = [int][math]::Ceiling(0.95*$scheduled)
    $last=$phase.start_us; $gap=0
    foreach ($s in $view.samples) {
        if ($null -ne $s.pixel_us -and $s.pixel_us -ge $phase.start_us -and $s.pixel_us -le $phase.end_us) {
            $gap=[math]::Max([long]$gap,[long]($s.pixel_us-$last)); $last=$s.pixel_us
        }
    }
    $gap=[math]::Max([long]$gap,[long]($phase.end_us-$last))
    # Use complete one-second receive buckets wholly inside this stable phase.
    $mediaBytes=[long]0; $secondsInside=0
    for ($i=0; $i -lt $received.compressed_bytes_per_second.Count; $i++) {
        $start=$view.watch_us + [long]$i*1000000
        if ($start -ge $phase.start_us -and $start+1000000 -le $phase.end_us) {
            $mediaBytes += $received.compressed_bytes_per_second[$i]; $secondsInside++
        }
    }
    if (!$secondsInside) {throw 'No complete AV1 receiver bucket inside the allocation phase.'}
    [pscustomobject]@{eligible=$scheduled; matched=$deltas.Count; timely_75ms=$timely
        received_av1_kbps=[math]::Round($mediaBytes * 8 / 1000 / $secondsInside); rate_sample_seconds=$secondsInside
        p95_us=$(if ($rank -gt 0 -and $rank -le $deltas.Count) {$deltas[$rank-1]}); max_gap_us=$gap
        deadline_met=($rank -gt 0 -and $timely -ge $rank -and $gap -le 250000)}
}

function Get-AllocationVoiceScore($phase, $report, $watchStart) {
    foreach ($v in $report.opus_voice) {
        if ($null -eq $v.measured_pcm_latency_us) { throw 'Missing per-block decoded PCM observations.' }
        $begin = [math]::Max(0,[int][math]::Ceiling(($phase.start_us-$watchStart)/10000))
        $end = [math]::Min($v.scheduled,[int][math]::Ceiling(($phase.end_us-75000-$watchStart)/10000))
        if ($end -le $begin) { throw 'No eligible PCM blocks in the phase.' }
        $timely = 0
        $last = $phase.start_us
        $longest = 0L
        for ($i=$begin; $i -lt $end; $i++) {
            $delay = $v.measured_pcm_latency_us[$i]
            if ($null -ne $delay -and $delay -le 75000) { $timely++ }
        }
        # Include older blocks decoded during this interval. The 75 ms cutoff
        # applies to eligible input blocks, never to observed output gaps.
        for ($i=0; $i -lt $v.measured_pcm_latency_us.Count; $i++) {
            $delay = $v.measured_pcm_latency_us[$i]
            if ($null -eq $delay) { continue }
            $observed = $watchStart + 10000L*$i + $delay
            if ($observed -lt $phase.start_us -or $observed -gt $phase.end_us) { continue }
            $longest = [math]::Max([long]$longest,[long]($observed-$last))
            $last = $observed
        }
        $longest = [math]::Max([long]$longest,[long]($phase.end_us-$last))
        [pscustomobject]@{ track=$v.track; scheduled=$end-$begin; timely_75ms=$timely; longest_pcm_gap_us=$longest
            deadline_met=($timely -ge [math]::Ceiling(0.95*($end-$begin)) -and $longest -le 250000) }
    }
}

function Complete-AutoAllocationStep($step, $primary, $root, $codecPath) {
    $late = $step.secondary_report
    foreach ($track in $step.late_tracks) {
        Copy-Item -LiteralPath (Join-Path $root "source-$track.presents.json") -Destination $step.secondary_dir
        foreach ($suffix in 'view','dxgi','composed') {
            $file = "source-$track.$suffix.json"
            Copy-Item -LiteralPath (Join-Path $step.secondary_dir $file) -Destination (Join-Path $step.secondary_dir "late-$file")
        }
    }
    $scorer = Start-AllocationViewer $codecPath (@('score-capture') + $step.late_tracks) $step.secondary_dir
    try {
        if (!$scorer.process.WaitForExit(15000)) { $scorer.process.Kill($true); throw 'Late viewer capture scorer timed out.' }
        if ($scorer.process.ExitCode) { throw $scorer.error.Result }
        $lateStages = @($scorer.output.Result | ConvertFrom-Json -NoEnumerate)[0]
    } finally { $scorer.process.Dispose() }
    $viewers = @(
        @{name='incumbent'; dir=$root; report=$primary}
        @{name='late'; dir=$step.secondary_dir; report=$late}
    )
    foreach ($viewer in $viewers) {
        $viewer.tiles = foreach ($t in $viewer.report.tracks) {
            $track = $t.track
            $prefix = Join-Path $viewer.dir "source-$track"
            $clock = Get-Content -Raw "$prefix.json" | ConvertFrom-Json
            $presents = Get-Content -Raw "$prefix.presents.json" | ConvertFrom-Json
            $view = Get-Content -Raw "$prefix.view.json" | ConvertFrom-Json
            $composed = Get-Content -Raw "$prefix.composed.json" | ConvertFrom-Json -NoEnumerate
            $capture = [pscustomobject]@{ watch_us=$view.watch_us; samples=@(foreach ($e in $composed[1]) {
                [pscustomobject]@{ id=$e[0]; pixel_us=$e[2] }
            })}
            $first = @($presents | Where-Object id -eq $t.first_source_id)
            if ($first.Count -ne 1 -or $null -eq $first[0].encoded_offset_us) { throw "Missing encoder output for first verified track $track picture." }
            $encoded = $clock.epoch_us+$first[0].encoded_offset_us-$view.watch_us
            $startup = [pscustomobject]@{ viewer=$viewer.name; track=$track; first_id=$t.first_source_id
                subscribed_us=$t.subscribed_after_watch_us; decoder_ready_us=$t.decoder_ready_after_watch_us
                source_present_us=$clock.epoch_us+$first[0].present_offset_us-$view.watch_us
                source_capture_us=$clock.epoch_us+$first[0].captured_offset_us-$view.watch_us
                encoder_output_us=$encoded; decoder_input_us=$t.watch_to_first_decoder_input_us
                encoder_output_to_decoder_input_us=$t.watch_to_first_decoder_input_us-$encoded
                first_complete_keyframe_bytes=$t.received_media.first_keyframe_bytes
                decoder_pixel_us=$t.watch_to_first_pixel_us; clock_uncertainty_us=$clock.uncertainty_us+$view.uncertainty_us+2 }
            @{track=$track; clock=$clock; presents=$presents; view=$view; capture=$capture; uncertainty=$composed[0]; received=$t.received_media; startup=$startup}
        }
    }
    $lateClock = @($viewers[1].tiles)[0].view
    $incumbentClock = @($viewers[0].tiles)[0].view
    $transitions = @(
        [pscustomobject]@{name='late_watch_start'; start_us=$lateClock.watch_us; end_us=$lateClock.watch_us+2000000}
        [pscustomobject]@{name='late_watch_end'; start_us=$lateClock.end_us; end_us=$lateClock.end_us+2000000}
        [pscustomobject]@{name='incumbent_watch_start'; start_us=$incumbentClock.watch_us; end_us=$incumbentClock.watch_us+2000000}
    )
    $stableOk = $transitionOk = $true
    foreach ($phase in @($step.phases) + $transitions) {
        $scores = foreach ($viewer in $viewers) {
            if ($viewer.name -eq 'late' -and $phase.name -notin 'shared','late_watch_start') { continue }
            $tiles = foreach ($t in $viewer.tiles) {
                $commonBound = $t.clock.uncertainty_us+2
                $pixel = Get-AllocationVideoScore $phase $t.presents $t.clock.epoch_us $t.view ($commonBound+$t.view.uncertainty_us) $t.received
                $window = Get-AllocationVideoScore $phase $t.presents $t.clock.epoch_us $t.capture ($commonBound+$t.uncertainty) $t.received
                [pscustomobject]@{track=$t.track; decoded=$pixel; viewer_capture=$window}
            }
            $audio = @(Get-AllocationVoiceScore $phase $viewer.report (@($viewer.tiles)[0].view.watch_us))
            $gapLimit = if ($phase.name -eq "$($viewer.name)_watch_start") { 250000 } else { 100000 }
            $ok = $audio.Count -eq 2 -and @($audio | Where-Object { !$_.deadline_met }).Count -eq 0 -and
                @($tiles | Where-Object { !$_.decoded.deadline_met -or !$_.viewer_capture.deadline_met -or $_.viewer_capture.max_gap_us -gt $gapLimit }).Count -eq 0
            if ($phase.name -in 'late_watch_start','late_watch_end','incumbent_watch_start') {
                if ($viewer.name -eq 'incumbent') { $transitionOk = $transitionOk -and $ok }
            } else { $stableOk = $stableOk -and $ok }
            [pscustomobject]@{ name=$viewer.name; capture_gap_limit_us=$gapLimit; received_video_kbps=($tiles.decoded.received_av1_kbps | Measure-Object -Sum).Sum; tiles=@($tiles); voice=$audio; phase_deadlines_met=$ok }
        }
        $phase | Add-Member -NotePropertyName viewers -NotePropertyValue @($scores)
    }
    $controlOk = $true
    foreach ($phase in $step.phases) {
        $controlOk = $controlOk -and $phase.egress_cap_verified
        foreach ($g in $phase.grants) {
            $reason = if ($g.effective_kbps -eq 0) { 'no_viewers' } elseif ($g.effective_kbps -lt 50000) { 'server_upload' } else { '' }
            $controlOk = $controlOk -and $g.requested_kbps -eq 50000 -and ($g.limiting_reason ?? '') -eq $reason
        }
        foreach ($v in $phase.viewers) {
            foreach ($tile in $v.tiles) {
                $granted = $phase.grants[$tile.track-21].effective_kbps
                $actual = $tile.decoded.received_av1_kbps
                $controlOk = $controlOk -and $granted -gt 0 -and $actual -ge 0.9*$granted -and $actual -le 1.1*$granted
            }
        }
    }
    $lateOk = @($lateStages).Count -eq $step.late_tracks.Count -and @($lateStages | Where-Object {
        !$_.present_to_viewer_wgc_readback.deadline_met -or !$_.present_to_viewer_present_return.deadline_met -or
        $_.max_viewer_wgc_gap_us -gt 250000 -or !$_.viewer_capture_continuity.within_limit -or $_.missing_scheduled_source_presents -ne 0
    }).Count -eq 0 -and @($late.tracks | Where-Object {
        $_.invalid_ids -or !$_.same_host_scheduled_to_pixel.deadline_met -or $_.max_pixel_gap_us -gt 250000
    }).Count -eq 0 -and $late.opus_voice.Count -eq 2 -and 8 -in $late.opus_voice.track -and 9 -in $late.opus_voice.track -and
        @($late.opus_voice | Where-Object { !$_.deadline_met -or $_.connection_error -or !$_.matched }).Count -eq 0 -and
        !$late.viewer_window_capture.capture_error -and !$late.viewer_window_capture.sample_buffer_dropped -and !$late.viewer_window_capture.window_closed_early -and
        @($late.viewer_window_capture.slots | Where-Object { $_.foreign_ids -or $_.backward_ids -or $_.reappeared_old_ids -or $_.invalid_markers_after_first_valid }).Count -eq 0
    [pscustomobject]@{ join_order=$step.order; requested_kbps_per_source=50000; server_upload_cap_kbps=75000; video_payload_budget_kbps=$step.payload_kbps
        startup_paths=@(foreach ($v in $viewers) { foreach ($t in $v.tiles) { $t.startup } })
        late_command_startup=$late.command_startup
        phases=$step.phases; transitions=$transitions; control_verified=$controlOk; phase_media_deadlines_met=$stableOk
        late_join_scored_in_checkpoint=$true; late_join_two_second_deadlines_met=$transitions[0].viewers[1].phase_deadlines_met
        incumbent_transitions_met=$transitionOk; late_viewer_met=$lateOk; late_tracks=$late.tracks; late_voice=$late.opus_voice
        late_viewer_stages=@($lateStages); checkpoint_met=($controlOk -and $stableOk -and $transitionOk -and $lateOk -and $transitions[0].viewers[1].phase_deadlines_met) }
}

function Complete-NativeAllocationStep($step, $primary, $root, $codecPath) {
    $source=Get-Content -Raw (Join-Path $root 'source-21.json') | ConvertFrom-Json
    $presents=Get-Content -Raw (Join-Path $root 'source-21.presents.json') | ConvertFrom-Json
    $a=Get-Content -Raw (Join-Path $root 'source-21.view.json') | ConvertFrom-Json
    $bFile=Join-Path $step.secondary_dir 'source-21.view.json'
    $b=Get-Content -Raw $bFile | ConvertFrom-Json
    Copy-Item -LiteralPath $bFile -Destination (Join-Path $step.secondary_dir 'second-viewer-pixels.json')
    Copy-Item -LiteralPath (Join-Path $root 'source-21.presents.json') -Destination $step.secondary_dir
    $score = Start-AllocationViewer $codecPath @('score-capture','21') $step.secondary_dir
    try {
        if (!$score.process.WaitForExit(10000)) { $score.process.Kill($true); throw 'Late viewer capture scorer timed out.' }
        if ($score.process.ExitCode) { throw "Late viewer capture scorer failed. $($score.error.Result)" }
        $lateStages = @($score.output.Result | ConvertFrom-Json)[0]
    } finally { $score.process.Dispose() }
    foreach ($sidecar in 'dxgi','composed') {
        $path = Join-Path $step.secondary_dir "source-21.$sidecar.json"
        if (Test-Path -LiteralPath $path) { Copy-Item -LiteralPath $path -Destination (Join-Path $step.secondary_dir "second-viewer-$sidecar.json") }
    }
    $transitions = @(
        [pscustomobject]@{name='late_watch_start'; start_us=$b.watch_us; end_us=$b.watch_us+2000000}
        [pscustomobject]@{name='late_watch_end'; start_us=$b.end_us; end_us=$b.end_us+2000000}
    )
    foreach ($phase in @($step.phases) + $transitions) {
        $phase | Add-Member -NotePropertyName viewer_a -NotePropertyValue (Get-AllocationVideoScore $phase $presents $source.epoch_us $a ($source.uncertainty_us+$a.uncertainty_us+2) $primary.tracks[0].received_media)
        if ($phase.name -in @('shared','late_watch_start')) {
            $phase | Add-Member -NotePropertyName viewer_b -NotePropertyValue (Get-AllocationVideoScore $phase $presents $source.epoch_us $b ($source.uncertainty_us+$b.uncertainty_us+2) $step.secondary_report.tracks[0].received_media)
        }
        $voice = @(Get-AllocationVoiceScore $phase $primary $a.watch_us)
        $phase | Add-Member -NotePropertyName voice -NotePropertyValue @($voice)
    }
    $one,$two,$restored = $step.phases
    $verified = !$one.limiting_reason -and $two.limiting_reason -eq 'server_upload' -and !$restored.limiting_reason -and
        @($step.phases | Where-Object { !$_.egress_cap_verified }).Count -eq 0 -and
        $two.wire_kbps.source_a -lt $one.wire_kbps.source_a -and $two.wire_kbps.source_a -lt $restored.wire_kbps.source_a -and
        $two.viewer_a.received_av1_kbps -lt $one.viewer_a.received_av1_kbps -and $two.viewer_a.received_av1_kbps -lt $restored.viewer_a.received_av1_kbps -and
        $two.wire_kbps.viewer_b -gt 0 -and $two.viewer_b.matched -gt 0 -and ($step.secondary_report.tracks[0].invalid_ids -eq 0)
    # Incumbent video and voice must keep playing across both membership changes.
    # The new watcher's initial blackout is scored separately over its full Watch.
    $transitionsOk = @($transitions | Where-Object {
        !$_.viewer_a.deadline_met -or $_.viewer_a.max_gap_us -gt 100000 -or
            @($_.voice | Where-Object { !$_.deadline_met }).Count
    }).Count -eq 0
    [pscustomobject]@{source_target_policy='manual'; server_upload_cap_kbps=75000; video_payload_budget_kbps=$step.payload_kbps
        phases=$step.phases; transitions=$transitions; control_verified=$verified; incumbent_transitions_met=$transitionsOk
        late_viewer=$step.secondary_report.tracks[0]; late_viewer_stages=$lateStages
        phase_media_deadlines_met=(@($step.phases | Where-Object { !$_.viewer_a.deadline_met -or @($_.voice | Where-Object { !$_.deadline_met }).Count }).Count -eq 0 -and $two.viewer_b.deadline_met)}
}
