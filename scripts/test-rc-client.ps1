# RC regressions run against a temporary server and isolated browser profiles.
param(
    [string]$Binary = 'target/debug/noise-server.exe',
    [ValidateSet('All','Unit','Browser','Journeys')][string]$Suite = 'All'
)
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path $PSScriptRoot)
$previous = $env:NOISE_TEST_BROWSER_SOFTWARE
$previousBinary = $env:NOISE_TEST_SERVER_BINARY
$previousMotion = $env:NOISE_TEST_MOTION
function Invoke-NoiseNodeCheck([string[]]$Arguments, [string]$Label) {
    if (!$Label) {
        $file = $Arguments | Where-Object { $_ -like '*.mjs' } | Select-Object -First 1
        $Label = [IO.Path]::GetFileNameWithoutExtension($file) -replace '[^a-zA-Z0-9_-]', '_'
        $Label += ($Arguments | Where-Object { $_ -in '--bridge','--lifecycle','--motion-recovery' } | ForEach-Object { " $_" })
    }
    Write-Output "Running $Label"
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $result = 'Failed'
    try {
        & node @Arguments
        if ($LASTEXITCODE -ne 0) { throw "Failed client check: $Label" }
        $result = 'Passed'
    } finally {
        $seconds = [math]::Round($timer.Elapsed.TotalSeconds, 2)
        Write-Output "$result $Label in $seconds s"
        # Report only fixed labels, status and elapsed time, never test output.
        if ($env:GITHUB_STEP_SUMMARY) {
            Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Encoding utf8 -Value "| $Label | $result | $seconds |"
        }
    }
}
try {
    $env:NOISE_TEST_BROWSER_SOFTWARE = '1'
    $server = (Resolve-Path -LiteralPath $Binary).Path
    $env:NOISE_TEST_SERVER_BINARY = $server
    if ($env:GITHUB_STEP_SUMMARY) {
        Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Encoding utf8 -Value @(
            "### Client checks ($Suite)", '', '| Scenario | Result | Seconds |', '| --- | --- | ---: |'
        )
    }
    # Fail early on user-visible regressions. These remain part of their
    # original suites and run once each in All.
    if ($Suite -ne 'Browser') {
        Invoke-NoiseNodeCheck @('--test','scripts/test-auth-persistence.mjs') 'Sign in, restore and revoke sessions'
        Invoke-NoiseNodeCheck @('scripts/browser/mac-call.mjs') 'Mac call menu, muted rejoin and paused viewer'
        Invoke-NoiseNodeCheck @('scripts/browser/call-sleep.mjs') 'No open mic after sleep or a restored tab'
    }
    if ($Suite -ne 'Unit') {
        Invoke-NoiseNodeCheck @('scripts/test-web-rooms.mjs','--binary',$server) 'Invite, reconnect, chat and watch two streams'
        Invoke-NoiseNodeCheck @('scripts/browser/dm-inbox.mjs','--binary',$server) 'Find a DM and catch up on unread messages'
        Invoke-NoiseNodeCheck @('scripts/browser/audio-switch.mjs','--browser=auto','--check-game-stats') 'Change stream audio while talking'
        Invoke-NoiseNodeCheck @('scripts/browser/mobile.mjs','--binary',$server,'--only','home-screen,watch-from-chat,offline-reload') 'Phone rotation, return to chat and reconnect offline'
        Invoke-NoiseNodeCheck @('scripts/test-web-rooms.mjs','--binary',$server,'--moderator-move') 'Move a live call between rooms'
        Invoke-NoiseNodeCheck @('scripts/test-soundboard-burst.mjs','--binary',$server) 'Play and stop soundboard clips for two listeners'
    }
    if ($Suite -eq 'Journeys') { return }
    if ($Suite -ne 'Browser') {
        # Only known independent files share the two-worker budget. Keep
        # browsers, servers, timing probes and new suites isolated by default.
        $batch = @(
            'auto-codecs','avatar-gif','chat','chat-attachments','cross-dm','design-system',
            'desktop-bridge','desktop-keys','invites','notification-sounds','palette','phone-voice',
            'rc10-streaming','rc11-notifications','rc9-browser','rc9-callbacks','rc9-scene',
            'replay-audio','replay-soak','rtc-link','settings-ducking','stream-quality',
            'threads','voice-invites','voice-ns','mic-audio'
        ) | ForEach-Object { "test-$_.mjs" }
        $files = $batch | ForEach-Object { "scripts/$_" }
        Invoke-NoiseNodeCheck (@('--test','--test-concurrency=2') + $files) 'Independent client checks'
        $integration = 'test-rc10-ui.mjs','test-browser-offline.mjs','test-web-rooms.mjs','test-soundboard-burst.mjs','test-browser-media.mjs'
        foreach ($script in Get-ChildItem -LiteralPath scripts -Filter 'test-*.mjs' -File | Sort-Object Name) {
            if ($script.Name -in $integration -or $script.Name -in $batch -or $script.Name -eq 'test-auth-persistence.mjs') { continue }
            if ($script.Name -eq 'test-desktop-sheet.mjs') {
                foreach ($motion in @('no-preference','reduce')) {
                    $env:NOISE_TEST_MOTION = $motion
                    Write-Output ("NOISE_TEST_MOTION=" + $motion)
                    Invoke-NoiseNodeCheck @('--test',$script.FullName) "Sharing sheet ($motion)"
                }
                $env:NOISE_TEST_MOTION = $previousMotion
                continue
            }
            Invoke-NoiseNodeCheck @('--test',$script.FullName)
        }
        Invoke-NoiseNodeCheck @('scripts/check-theme-contrast.mjs')
    }
    if ($Suite -ne 'Unit') {
        Invoke-NoiseNodeCheck @('scripts/browser/design-system.mjs')
        Invoke-NoiseNodeCheck @('scripts/browser/consistency.mjs','--binary',$server) 'Measure screens against the design rules'
        Invoke-NoiseNodeCheck @('scripts/browser/foundations.mjs') 'Compare settings, join and sharing layouts'
        Invoke-NoiseNodeCheck @('scripts/browser/settings-profiles.mjs',$server) 'Save, relink and forget a headset'
        Invoke-NoiseNodeCheck @('scripts/browser/join-devices.mjs') 'Check devices privately before switching rooms'
        Invoke-NoiseNodeCheck @('scripts/browser/mic-comparison.mjs') 'Private mic recording and replay'
        Invoke-NoiseNodeCheck @('scripts/browser/voice.mjs','--binary',$server,'--only','V08-settings,A1-device-menus,W151-personal-mixer,M-output-caret,R5-phone-dock,no-page-errors','--sizes','1440,820,390') 'Voice settings and personal mixer'
        Invoke-NoiseNodeCheck @('scripts/browser/voice.mjs','--binary',$server,'--only','W126-output,W159-call-test,E45-choose,B5-phone-mic-focus,R5-phone-banners,no-page-errors','--sizes','1440,390') 'Recover after losing an audio device'
        Invoke-NoiseNodeCheck @('scripts/browser/workspace-wash.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/app-shell.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/chat-feedback.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/invites.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/parity.mjs','--binary',$server) 'One behaviour on every client'
        Invoke-NoiseNodeCheck @('scripts/browser/sidebar.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/chat-touch.mjs',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/role-autosave.mjs',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/playback-controls.mjs')
        Invoke-NoiseNodeCheck @('scripts/test-rc10-ui.mjs',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/chat-attachments.mjs',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/password-and-offline-invites.mjs')
        Invoke-NoiseNodeCheck @('scripts/test-browser-offline.mjs',$server)
        Invoke-NoiseNodeCheck @('scripts/test-browser-media.mjs','--server-bin',$server,'--browser','auto')
        Invoke-NoiseNodeCheck @('scripts/browser/stream-quality.mjs')
        Invoke-NoiseNodeCheck @('scripts/browser/stream-quality.mjs','--bridge')
        Invoke-NoiseNodeCheck @('scripts/browser/stream-quality.mjs','--lifecycle')
        Invoke-NoiseNodeCheck @('scripts/browser/web-stream-throughput.mjs')
        Invoke-NoiseNodeCheck @('scripts/browser/web-stream-throughput.mjs','--motion-recovery')
    }
} finally {
    $env:NOISE_TEST_MOTION = $previousMotion
    $env:NOISE_TEST_SERVER_BINARY = $previousBinary
    $env:NOISE_TEST_BROWSER_SOFTWARE = $previous
    Pop-Location
}
