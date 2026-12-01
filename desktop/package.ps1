param(
    [string]$Version = '1.0.0',
    [Parameter(Mandatory)][string]$Notices,
    [string]$WixDll
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$release = Join-Path $root 'target/release'
$noticesPath = (Resolve-Path -LiteralPath $Notices).Path
if ((Get-Item -LiteralPath $noticesPath).Length -lt 1000) { throw 'Expected compiled third-party notices.' }
$output = Join-Path $root 'target/Noise-Windows-x64.msi'
$arguments = @('build', (Join-Path $PSScriptRoot 'Noise.wxs'), '-arch', 'x64',
    '-d', "Version=$Version", '-d', "ReleaseDir=$release", '-d', "Notices=$noticesPath",
    '-intermediateFolder', (Join-Path $root 'target/msi-obj'), '-o', $output)
if ($WixDll) { & dotnet $WixDll @arguments } else { & wix @arguments }
if ($LASTEXITCODE) { throw 'Windows Installer build failed.' }
Write-Output $output
