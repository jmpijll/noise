param(
    [ValidateSet('debug','release')][string]$Configuration = 'release',
    [switch]$Test
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
if (-not (Test-Path -LiteralPath $compiler)) {
    $compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework\v4.0.30319\csc.exe'
}
Push-Location $repo
try {
    $cargoArgs = @('build','--locked','--bin','noise-probe','--bin','noise-server','--features','native-nvidia,windows-capture,windows-audio,opus-audio','--target-dir','target')
    if ($Configuration -eq 'release') { $cargoArgs += '--release' }
    & cargo @cargoArgs
    if ($LASTEXITCODE) { throw 'Could not build the native transport.' }
    $output = Join-Path $repo "target/$Configuration"
    $art = Join-Path $output 'desktop-brand'
    & "$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -STA -File (Join-Path $PSScriptRoot 'brand.ps1') -OutputDirectory $art
    if ($LASTEXITCODE) { throw 'Could not render the shared brand assets.' }
    $source = @('/nologo','/codepage:65001','/optimize+','/warn:4','/nowarn:0649','/reference:System.Windows.Forms.dll',
        '/reference:System.Xaml.dll','/reference:System.Drawing.dll','/reference:System.Web.Extensions.dll',
        "/reference:$(Split-Path $compiler)\WPF\PresentationCore.dll","/reference:$(Split-Path $compiler)\WPF\WindowsBase.dll",
        "/win32icon:$art\Noise.ico", '/win32manifest:desktop\Noise.manifest', "/resource:$art\icon.png,icon", "/resource:$art\wordmark.png,wordmark",
        "/resource:$art\wordmark-light-ink.png,wordmark-light-ink",
        '/resource:assets\portraits.png,default-portraits',
        '/resource:assets\fonts\figtree\Figtree-Regular.ttf,Figtree-Regular.ttf',
        '/resource:assets\fonts\figtree\Figtree-Bold.ttf,Figtree-Bold.ttf',
        '/resource:assets\fonts\figtree\OFL.txt,Figtree-OFL.txt','desktop\Dpi.cs','desktop\InterfaceFont.cs','desktop\ControlChrome.cs',
        'desktop\Version.cs','desktop\NativeClient.cs','desktop\Noise.cs','desktop\Entry.cs','desktop\WindowChrome.cs','desktop\Servers.cs','desktop\Hosting.cs','desktop\WorkspaceSettings.cs','desktop\Appearance.cs','desktop\Media.cs','desktop\VoiceDock.cs','desktop\RoomWorkspace.cs','desktop\Extras.cs','desktop\InviteModeration.cs','desktop\Files.cs','desktop\AttachmentPreviews.cs')
    & $compiler /target:winexe "/out:$output\Noise.exe" @source
    if ($LASTEXITCODE) { throw 'Could not build the Windows client.' }
    if ($Test) {
        $fixtureArgs = @('build','--locked','--example','desktop-presence-fixture','--target-dir','target')
        if ($Configuration -eq 'release') { $fixtureArgs += '--release' }
        & cargo @fixtureArgs
        if ($LASTEXITCODE) { throw 'Could not build the synthetic presence fixture.' }
        & $compiler /target:exe /define:DESKTOP_TEST "/out:$output\Noise.DesktopCheck.exe" @source 'desktop\DesktopCheck.cs' 'desktop\MediaCheck.cs' 'desktop\FilesCheck.cs' 'desktop\HostingCheck.cs'
        if ($LASTEXITCODE) { throw 'Could not build the desktop check.' }
    }
    Write-Output (Join-Path $output 'Noise.exe')
} finally {
    Pop-Location
}
