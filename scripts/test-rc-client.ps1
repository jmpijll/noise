# RC regressions run against a temporary server and isolated browser profiles.
param(
    [string]$Binary = 'target/debug/noise-server.exe',
    [ValidateSet('All','Unit','Browser')][string]$Suite = 'All'
)
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path $PSScriptRoot)
$previous = $env:NOISE_TEST_BROWSER_SOFTWARE
$previousBinary = $env:NOISE_TEST_SERVER_BINARY
$previousMotion = $env:NOISE_TEST_MOTION
function Invoke-NoiseNodeCheck([string[]]$Arguments) {
    Write-Output ("node " + ($Arguments -join ' '))
    & node @Arguments
    if ($LASTEXITCODE -ne 0) { throw "Failed client check $($Arguments -join ' ')" }
}
try {
    $env:NOISE_TEST_BROWSER_SOFTWARE = '1'
    $server = (Resolve-Path -LiteralPath $Binary).Path
    $env:NOISE_TEST_SERVER_BINARY = $server
    $integration = 'test-rc10-ui.mjs','test-browser-offline.mjs','test-web-rooms.mjs','test-soundboard-burst.mjs','test-browser-media.mjs'
    if ($Suite -ne 'Browser') {
        foreach ($script in Get-ChildItem -LiteralPath scripts -Filter 'test-*.mjs' -File | Sort-Object Name) {
            if ($script.Name -in $integration) { continue }
            if ($script.Name -eq 'test-desktop-sheet.mjs') {
                foreach ($motion in @('no-preference','reduce')) {
                    $env:NOISE_TEST_MOTION = $motion
                    Write-Output ("NOISE_TEST_MOTION=" + $motion)
                    Invoke-NoiseNodeCheck @('--test',$script.FullName)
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
        Invoke-NoiseNodeCheck @('scripts/browser/workspace-wash.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/app-shell.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/dm-inbox.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/chat-feedback.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/invites.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/sidebar.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/chat-touch.mjs',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/role-autosave.mjs',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/playback-controls.mjs')
        Invoke-NoiseNodeCheck @('scripts/test-rc10-ui.mjs',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/chat-attachments.mjs',$server)
        Invoke-NoiseNodeCheck @('scripts/browser/password-and-offline-invites.mjs')
        Invoke-NoiseNodeCheck @('scripts/test-browser-offline.mjs',$server)
        Invoke-NoiseNodeCheck @('scripts/test-web-rooms.mjs','--binary',$server)
        Invoke-NoiseNodeCheck @('scripts/test-web-rooms.mjs','--binary',$server,'--moderator-move')
        Invoke-NoiseNodeCheck @('scripts/test-soundboard-burst.mjs','--binary',$server)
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
