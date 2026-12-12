param(
    # Default: Cargo.toml's version with a fourth field, the same as the
    # binaries' FILEVERSION (build.rs fourth_field): rc.N (1-999) is N, the
    # final release 1000 (2.0.0-rc.3 -> 2.0.0.3, 2.0.0 -> 2.0.0.1000), so the
    # final's files are newer than every rc's and always replace them.
    # Windows Installer compares only the first three fields of the product
    # version, and MajorUpgrade allows same-version upgrades, so rc.2's 2.0.0,
    # then rc.3, then the final each install silently over the one before.
    [string]$Version,
    [string]$Notices,
    [string]$WixDll,
    # Build only Noise-Setup.exe around this existing MSI: no MSI, zip,
    # checksums or downloads folder. Of target/release it needs only
    # desktop-brand (build.ps1 renders it, or brand.ps1 on its own).
    [string]$Msi
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$cargo = Get-Content -Raw -LiteralPath (Join-Path $root 'Cargo.toml')
if ($cargo -notmatch '(?m)^version\s*=\s*"(\d+\.\d+\.\d+)"') { throw 'No package version in Cargo.toml.' }
$cargoVersion = $Matches[1]
$pre = if ($cargo -match '(?m)^desktop_prerelease\s*=\s*"([^"]*)"') { $Matches[1] } else { '' }
# The display version: Cargo's version plus -rc.N for a prerelease, as the
# download manifest and the setup's theme show it.
$displayVersion = if ($pre) { "$cargoVersion-$pre" } else { $cargoVersion }
if (!$Version) {
    if ($pre) {
        if ($pre -notmatch '^rc\.[1-9]\d{0,2}$') { throw "desktop_prerelease must be rc.1 to rc.999, not $pre." }
        $Version = "$cargoVersion." + $pre.Substring(3)
    } else {
        $Version = "$cargoVersion.1000"
    }
}
$release = Join-Path $root 'target/release'
function Invoke-Wix([string[]]$WixArguments) {
    if ($WixDll) { & dotnet $WixDll @WixArguments } else { & wix @WixArguments }
}
if ($Msi) {
    $output = (Resolve-Path -LiteralPath $Msi).Path
} else {
    if (!$Notices) { throw 'Pass -Notices (the compiled third-party notices), or -Msi to build only the setup.' }
    $noticesPath = (Resolve-Path -LiteralPath $Notices).Path
    $licensePath = (Resolve-Path -LiteralPath (Join-Path $root 'LICENSE')).Path
    if ((Get-Item -LiteralPath $noticesPath).Length -lt 1000) { throw 'Expected compiled third-party notices.' }
    $output = Join-Path $root 'target/Noise-Windows-x64.msi'
    $arguments = @('build', (Join-Path $PSScriptRoot 'Noise.wxs'), '-arch', 'x64',
        '-d', "Version=$Version", '-d', "ReleaseDir=$release", '-d', "Notices=$noticesPath", '-d', "LicenseFile=$licensePath",
        '-intermediateFolder', (Join-Path $root 'target/msi-obj'), '-o', $output)
    Invoke-Wix $arguments
    if ($LASTEXITCODE) { throw 'Windows Installer build failed.' }
    Write-Output $output
}

# Noise-Setup.exe (Noise-Setup.wxs) chains the Visual C++ runtime, the WebView2
# bootstrapper and the MSI. Microsoft's redistributables are downloaded once
# into target/prereq and embedded; each must carry a valid Microsoft signature.
$prereq = Join-Path $root 'target/prereq'
New-Item -ItemType Directory -Force -Path $prereq | Out-Null
$prerequisites = [ordered]@{
    'vc_redist.x64.exe' = 'https://aka.ms/vs/17/release/vc_redist.x64.exe'
    'MicrosoftEdgeWebview2Setup.exe' = 'https://go.microsoft.com/fwlink/p/?LinkId=2124703'
}
foreach ($name in $prerequisites.Keys) {
    $path = Join-Path $prereq $name
    if (!(Test-Path -LiteralPath $path)) {
        $partial = "$path.download"
        Invoke-WebRequest -UseBasicParsing -Uri $prerequisites[$name] -OutFile $partial
        Move-Item -LiteralPath $partial -Destination $path -Force
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $path
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '(^|, )O=Microsoft Corporation(,|$)') {
        throw "$path is not signed by Microsoft; delete it and package again."
    }
    if ($name -eq 'vc_redist.x64.exe') {
        $vi = (Get-Item -LiteralPath $path).VersionInfo
        $vcVersion = [version]::new($vi.FileMajorPart, $vi.FileMinorPart, $vi.FileBuildPart, $vi.FilePrivatePart)
        if ($vcVersion -lt [version]'14.44.0.0') {
            throw "$path is version $vcVersion (need 14.44.0.0 or newer); delete it and package again."
        }
    }
}
$wixExtensions = @('WixToolset.Bal.wixext', 'WixToolset.Util.wixext')
foreach ($extension in $wixExtensions) {
    Invoke-Wix @('extension', 'add', '-g', "$extension/4.0.6")
    if ($LASTEXITCODE) { throw "Could not add the WiX extension $extension 4.0.6." }
}
$setup = Join-Path $root 'target/Noise-Setup.exe'
$bundleArguments = @('build', (Join-Path $PSScriptRoot 'Noise-Setup.wxs'), '-arch', 'x64')
foreach ($extension in $wixExtensions) { $bundleArguments += @('-ext', $extension) }
$bundleArguments += @('-d', "Version=$Version", '-d', "DisplayVersion=$displayVersion", '-d', "ReleaseDir=$release",
    '-d', "Msi=$output", '-d', "PrereqDir=$prereq", '-intermediateFolder', (Join-Path $root 'target/setup-obj'), '-o', $setup)
Invoke-Wix $bundleArguments
if ($LASTEXITCODE) { throw 'Setup bundle build failed.' }
Write-Output $setup
if ($Msi) { return }
$portable = Join-Path $root 'target/Noise-Windows-x64.zip'
$payload = @('Noise.exe', 'noise-probe.exe', 'noise-server.exe') | ForEach-Object {Join-Path $release $_}
Compress-Archive -LiteralPath ($payload + @($noticesPath, $licensePath)) -DestinationPath $portable -Force
$hashes = Join-Path $root 'target/SHA256SUMS.txt'
$utf8 = [Text.UTF8Encoding]::new($false)
function Get-Sha256([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }
$rows = foreach ($path in @($setup, $output, $portable, $noticesPath)) {
    (Get-Sha256 $path) + '  ' + [IO.Path]::GetFileName($path)
}
[IO.File]::WriteAllLines($hashes, [string[]]$rows, $utf8)
Write-Output $portable
Write-Output $hashes

# target/downloads is what a host serves at /download/: the setup, the MSI,
# their checksums and manifest.json. The manifest's version is the display
# version.
$downloads = Join-Path $root 'target/downloads'
if (Test-Path -LiteralPath $downloads) { Remove-Item -LiteralPath $downloads -Recurse -Force }
New-Item -ItemType Directory -Path $downloads | Out-Null
$files = foreach ($entry in @(@{ Path = $setup; Kind = 'setup' }, @{ Path = $output; Kind = 'msi' })) {
    $copy = Join-Path $downloads ([IO.Path]::GetFileName($entry.Path))
    Copy-Item -LiteralPath $entry.Path -Destination $copy
    [ordered]@{ name = [IO.Path]::GetFileName($copy); kind = $entry.Kind; size = (Get-Item -LiteralPath $copy).Length; sha256 = (Get-Sha256 $copy) }
}
[IO.File]::WriteAllLines((Join-Path $downloads 'SHA256SUMS.txt'), [string[]]($files | ForEach-Object { $_.sha256 + '  ' + $_.name }), $utf8)
$manifest = [ordered]@{ version = $displayVersion; files = @($files) } | ConvertTo-Json -Depth 4 -Compress
[IO.File]::WriteAllText((Join-Path $downloads 'manifest.json'), $manifest + "`n", $utf8)
Write-Output $downloads
