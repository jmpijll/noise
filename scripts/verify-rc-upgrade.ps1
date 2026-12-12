# For a disposable Windows VM with WebView2 and the VC++ x64 runtime.
# -CleanPrerequisites instead installs the candidate Setup bundle on a guest
# WITHOUT the VC++ runtime (and, unless -AllowPreinstalledWebView2, without
# WebView2), checks from the Burn log that setup chained each prerequisite,
# then checks the runtime registrations, payload and uninstall. It needs an
# elevated session (vc_redist would otherwise wait on a UAC prompt) and
# network access for the WebView2 Evergreen bootstrapper.
param(
    [Parameter(Mandatory, ParameterSetName='Msi')][Parameter(Mandatory, ParameterSetName='Bundle')][string]$PreviousMsi,
    [Parameter(Mandatory, ParameterSetName='Msi')][string]$CandidateMsi,
    [Parameter(Mandatory, ParameterSetName='Bundle')][Parameter(Mandatory, ParameterSetName='Clean')][string]$CandidateSetup,
    [Parameter(Mandatory, ParameterSetName='Clean')][switch]$CleanPrerequisites,
    # Windows 11 ships WebView2; allow it and require setup to skip it.
    [Parameter(ParameterSetName='Clean')][switch]$AllowPreinstalledWebView2,
    # Assert a non-elevated standard-user session for per-user MSI or Bundle
    # install/upgrade (with prerequisites already present, so no UAC prompt).
    [Parameter(ParameterSetName='Msi')][Parameter(ParameterSetName='Bundle')][switch]$RequireStandardUser,
    # Optional reference from the same package build. Compare all installed
    # bytes, including helpers whose version strings may not change on upgrade.
    [string]$ExpectedPortable,
    [string]$PreviousVersion = '2.0.0-rc.8',
    [string]$CandidateVersion = '2.0.0-rc.9'
)
$ErrorActionPreference = 'Stop'
if ($env:NOISE_TEST_DISPOSABLE_GUEST -ne '1' -or
    (Get-CimInstance Win32_ComputerSystem).Model -notlike '*Virtual Machine*') {
    throw 'Only run this test in a disposable Windows guest.'
}
$app = Join-Path $env:LOCALAPPDATA 'Programs/Noise'
$profile = Join-Path $env:LOCALAPPDATA 'Noise'
$config = Join-Path $profile 'desktop.json'
if ((Test-Path $app) -or (Test-Path $profile) -or (Test-Path 'HKCU:/Software/Noise/Desktop') -or
    (Get-Process -Name Noise -ErrorAction SilentlyContinue)) {
    throw 'This guest already has a Noise installation or profile.'
}
$old = if ($PreviousMsi) { (Resolve-Path -LiteralPath $PreviousMsi).Path } else { $null }
$new = if ($CandidateSetup) { (Resolve-Path -LiteralPath $CandidateSetup).Path } else { (Resolve-Path -LiteralPath $CandidateMsi).Path }
function Invoke-NoiseSetup([string]$Action) {
    $log = Join-Path $pwd.Path "bundle-$Action.log"
    $process = Start-Process -FilePath $new -ArgumentList @("/$Action", '/quiet', '/norestart', '/log',
        ('"' + $log + '"')) -WindowStyle Hidden -PassThru -Wait
    if ($process.ExitCode -ne 0) { throw "Setup $Action returned $($process.ExitCode). See $log." }
    Write-Output "Setup $Action passed"
}
function Invoke-NoiseMsi([string]$Action, [string]$File, [string]$Step) {
    $log = Join-Path $pwd.Path "upgrade-$Step.log"
    $p = Start-Process msiexec.exe -ArgumentList @($Action, ('"' + $File + '"'), '/qn', '/norestart',
        '/L*v', ('"' + $log + '"')) -WindowStyle Hidden -PassThru -Wait
    if ($p.ExitCode -ne 0) { throw "MSI $Step returned $($p.ExitCode). See $log." }
}
function Assert-NoiseVersion([string]$Version) {
    $exe = Get-Item -LiteralPath (Join-Path $app 'Noise.exe')
    if ($exe.VersionInfo.ProductVersion -cne $Version) { throw "Expected $Version, found $($exe.VersionInfo.ProductVersion)" }
    foreach ($helper in 'noise-probe.exe','noise-server.exe') {
        if (!(Test-Path -LiteralPath (Join-Path $app $helper))) { throw "Missing $helper" }
    }
    Write-Output "Installed $Version"
}
function Assert-NoisePayload([string]$Archive) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $Archive).Path)
    try {
        $files = @('Noise.exe', 'noise-probe.exe', 'noise-server.exe', 'THIRD-PARTY-NOTICES.txt', 'LICENSE')
        if ($zip.Entries.Count -ne $files.Count) { throw 'Unexpected portable archive contents' }
        foreach ($name in $files) {
            $entry = $zip.GetEntry($name)
            if (!$entry) { throw "Missing $name in portable archive" }
            $stream = $entry.Open()
            try { $expected = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash }
            finally { $stream.Dispose() }
            $dest = if ($name -eq 'LICENSE') { 'LICENSE.txt' } else { $name }
            $actual = (Get-FileHash -LiteralPath (Join-Path $app $dest) -Algorithm SHA256).Hash
            if ($actual -cne $expected) { throw "Installer payload differs from portable archive for $name" }
            Write-Output "Installed $dest SHA256 $actual"
        }
    } finally { $zip.Dispose() }
}
$vcKey = 'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64'
$wvGuid = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
function Get-RegValue([Microsoft.Win32.RegistryHive]$Hive, [Microsoft.Win32.RegistryView]$View, [string]$Key, [string]$Name) {
    $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey($Hive, $View)
    try { $k = $base.OpenSubKey($Key); if ($k) { try { $k.GetValue($Name) } finally { $k.Dispose() } } }
    finally { $base.Dispose() }
}
$minVcVersion = [version]'14.44.0.0'
function Get-VcRuntime {
    $best = $null
    foreach ($view in 'Registry64','Registry32') {
        $installed = Get-RegValue LocalMachine $view $vcKey 'Installed'
        if ($installed -eq 1) {
            $entry = [pscustomobject]@{
                View = $view
                Minor = [int](Get-RegValue LocalMachine $view $vcKey 'Minor')
                Version = Get-RegValue LocalMachine $view $vcKey 'Version'
            }
            if (!$best -or $entry.Minor -gt $best.Minor) { $best = $entry }
        }
    }
    $best
}
function Get-VcRuntimeDll {
    $sys = if ([Environment]::Is64BitOperatingSystem -and ![Environment]::Is64BitProcess) {
        Join-Path $env:WINDIR 'Sysnative'
    } else {
        [Environment]::GetFolderPath('System')
    }
    $path = Join-Path $sys 'vcruntime140_1.dll'
    if (!(Test-Path -LiteralPath $path)) { return $null }
    $vi = (Get-Item -LiteralPath $path).VersionInfo
    [pscustomobject]@{
        Path = $path
        Version = [version]::new($vi.FileMajorPart, $vi.FileMinorPart, $vi.FileBuildPart, $vi.FilePrivatePart)
    }
}
function Test-VcRuntimeReady($Reg, $Dll) {
    ($null -ne $Reg) -and ($Reg.Minor -ge 44) -and ($null -ne $Dll) -and ($Dll.Version -ge $minVcVersion)
}
function Format-VcRuntime($Reg, $Dll) {
    $regText = if ($Reg) { "$($Reg.Version) ($($Reg.View))" } else { 'absent' }
    $dllText = if ($Dll) { "$($Dll.Version)" } else { 'absent' }
    "reg $regText, DLL $dllText"
}
function Get-WebView2Version {
    $pv = @(
        (Get-RegValue LocalMachine Registry64 "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$wvGuid" 'pv'),
        (Get-RegValue LocalMachine Registry64 "SOFTWARE\Microsoft\EdgeUpdate\Clients\$wvGuid" 'pv'),
        (Get-RegValue CurrentUser Registry64 "Software\Microsoft\EdgeUpdate\Clients\$wvGuid" 'pv')
    ) | Where-Object { $_ -and $_ -ne '0.0.0.0' }
    @($pv)[0]
}
function Assert-BurnPackage([string]$Log, [string]$Id, [bool]$ExpectInstall) {
    $text = Get-Content -LiteralPath $Log -Raw
    $detected = [regex]::Match($text, "Detected package: $Id, state: (\w+)")
    if (!$detected.Success) { throw "Burn log has no detect line for $Id" }
    $applied = [regex]::Match($text, "Applied execute package: $Id, result: (0x[0-9a-fA-F]+)(?:, restart: (\w+))?")
    if ($ExpectInstall) {
        if ($detected.Groups[1].Value -ne 'Absent') { throw "$Id detected as $($detected.Groups[1].Value), expected Absent" }
        if (!$applied.Success -or $applied.Groups[1].Value -ne '0x0') { throw "$Id was not applied successfully" }
        Write-Output "Setup chained $Id (restart: $($applied.Groups[2].Value))"
    } else {
        if ($detected.Groups[1].Value -ne 'Present') { throw "$Id detected as $($detected.Groups[1].Value), expected Present" }
        if ($applied.Success) { throw "$Id ran although it was detected as present" }
        Write-Output "Setup skipped present $Id"
    }
}
if ($CleanPrerequisites) {
    $principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Run -CleanPrerequisites elevated; an unattended vc_redist UAC prompt would hang.'
    }
    $vcBefore = Get-VcRuntime
    $vcDllBefore = Get-VcRuntimeDll
    # Uninstalling VC++ on Windows 11 can leave Installed=1 / Minor=44 in the
    # registry after removing System32\vcruntime140_1.dll; treat the runtime as
    # absent unless both the registry and the actual x64 DLL meet 14.44+.
    if (Test-VcRuntimeReady $vcBefore $vcDllBefore) {
        throw "Guest already has working VC++ runtime ($(Format-VcRuntime $vcBefore $vcDllBefore)); use a pristine guest."
    }
    $wvBefore = Get-WebView2Version
    if ($wvBefore -and !$AllowPreinstalledWebView2) { throw "Guest already has WebView2 $wvBefore; pass -AllowPreinstalledWebView2 on Windows 11." }
    Write-Output ("Before: VC++ $(Format-VcRuntime $vcBefore $vcDllBefore), WebView2 " + $(if ($wvBefore) { $wvBefore } else { 'absent' }))
    $installed = $null
    try {
        Invoke-NoiseSetup install
        $installed = $new
        $log = Join-Path $pwd.Path 'bundle-install.log'
        Assert-BurnPackage $log 'VCRedistX64' $true
        Assert-BurnPackage $log 'WebView2Runtime' (-not $wvBefore)
        $vcAfter = Get-VcRuntime
        $vcDllAfter = Get-VcRuntimeDll
        if (!(Test-VcRuntimeReady $vcAfter $vcDllAfter)) {
            throw "VC++ runtime 14.44 or newer is not ready after setup ($(Format-VcRuntime $vcAfter $vcDllAfter))"
        }
        $wvAfter = Get-WebView2Version
        if (!$wvAfter) { throw 'WebView2 is not registered after setup' }
        Write-Output "After: VC++ $(Format-VcRuntime $vcAfter $vcDllAfter), WebView2 $wvAfter"
        Assert-NoiseVersion $CandidateVersion
        if ($ExpectedPortable) { Assert-NoisePayload $ExpectedPortable }
        # --check-config loads the binary and its CRT imports; it does not
        # create a WebView2 environment. Run verify-rc-gateway for that.
        $probe = Start-Process -FilePath (Join-Path $app 'Noise.exe') -ArgumentList '--check-config' -WindowStyle Hidden -Wait -PassThru
        if ($probe.ExitCode -ne 0) { throw "Noise.exe --check-config returned $($probe.ExitCode)" }
        Write-Output 'Installed client starts with the chained runtime'
    } finally {
        if ($installed) { Invoke-NoiseSetup uninstall }
        foreach ($file in 'Noise.exe','noise-probe.exe','noise-server.exe','LICENSE.txt','THIRD-PARTY-NOTICES.txt') {
            if (Test-Path -LiteralPath (Join-Path $app $file)) { throw "Uninstall left $file installed" }
        }
    }
    if (!(Test-VcRuntimeReady (Get-VcRuntime) (Get-VcRuntimeDll)) -or !(Get-WebView2Version)) {
        throw 'Uninstall removed a permanent prerequisite'
    }
    Write-Output 'Uninstalled; permanent prerequisites kept'
    return
}
if ($RequireStandardUser) {
    $principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Run -RequireStandardUser in a non-elevated standard-user session.'
    }
    Write-Output "Standard user session verified ($env:USERNAME)"
}
$installed = $null
$before = $null
try {
    Invoke-NoiseMsi /i $old previous
    $installed = $old
    Assert-NoiseVersion $PreviousVersion
    New-Item -ItemType Directory -Path $profile -ErrorAction Stop | Out-Null
    $json = '{"servers":[{"name":"Guest","url":"https://guest.example.invalid/client/","lastUsed":1}],"lastServer":"https://guest.example.invalid/client/","prefs":{"duckPercent":20}}'
    [IO.File]::WriteAllText($config,$json,[Text.UTF8Encoding]::new($false))
    $before = (Get-FileHash -LiteralPath $config).Hash
    if ($CandidateSetup) {
        Invoke-NoiseSetup install
        if ($RequireStandardUser) {
            $log = Join-Path $pwd.Path 'bundle-install.log'
            Assert-BurnPackage $log 'VCRedistX64' $false
            Assert-BurnPackage $log 'WebView2Runtime' $false
        }
    } else {
        Invoke-NoiseMsi /i $new candidate
    }
    $installed = $new
    Assert-NoiseVersion $CandidateVersion
    if ($ExpectedPortable) { Assert-NoisePayload $ExpectedPortable }
    $probe = Start-Process -FilePath (Join-Path $app 'Noise.exe') -ArgumentList '--check-config' -WindowStyle Hidden -Wait -PassThru
    if ($probe.ExitCode -ne 0 -or (Get-FileHash -LiteralPath $config).Hash -cne $before) {
        throw 'Profile check or preservation failed'
    }
    Write-Output 'Profile unchanged and readable after upgrade'
} finally {
    if ($CandidateSetup -and $installed -eq $new) { Invoke-NoiseSetup uninstall }
    elseif ($installed) { Invoke-NoiseMsi /x $installed uninstall }
    foreach ($file in 'Noise.exe','noise-probe.exe','noise-server.exe','LICENSE.txt','THIRD-PARTY-NOTICES.txt') {
        if (Test-Path -LiteralPath (Join-Path $app $file)) { throw "Uninstall left $file installed" }
    }
    if ($before) {
        if (!(Test-Path -LiteralPath $config) -or (Get-FileHash -LiteralPath $config).Hash -cne $before) {
            throw 'Uninstall removed or modified the profile'
        }
        Write-Output 'Uninstalled with profile intact'
        Remove-Item -LiteralPath $config
        if (!(Get-ChildItem -LiteralPath $profile -Force)) { [IO.Directory]::Delete($profile) }
    }
}
