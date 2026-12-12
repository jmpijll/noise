param(
    [ValidateSet('debug','release')][string]$Configuration = 'release',
    [switch]$Test
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
Push-Location $repo
try {
    $output = Join-Path $repo "target/$Configuration"
    $art = Join-Path $output 'desktop-brand'
    & "$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -STA -File (Join-Path $PSScriptRoot 'brand.ps1') -OutputDirectory $art
    if ($LASTEXITCODE) { throw 'Could not render the shared brand assets.' }

    $features = 'native-nvidia,windows-capture,windows-audio,opus-audio,windows-desktop'
    $cargoArgs = @('build','--locked','--bin','Noise','--bin','noise-probe','--bin','noise-server','--features',$features,'--target-dir','target')
    if ($Configuration -eq 'release') { $cargoArgs += '--release' }
    & cargo @cargoArgs
    if ($LASTEXITCODE) { throw 'Could not build the native Noise desktop client and transport.' }

    $exe = Join-Path $output 'Noise.exe'
    if (-not (Test-Path -LiteralPath $exe)) { throw "Expected $exe to exist." }

    if ($Test) {
        & python scripts/test-rc-profile.py $exe
        if ($LASTEXITCODE) { throw 'Noise desktop profile self-check failed.' }
        & cargo test --locked --features $features --lib -- desktop:: share_bridge:: rtc::tests:: window_capture::share::tests::downstream window_capture::share::tests::manual --test-threads=2
        if ($LASTEXITCODE) { throw 'Noise desktop unit tests failed.' }
    }
    Write-Output $exe
} finally {
    Pop-Location
}
