param(
    [string]$Version = '1.4.4',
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
$portable = Join-Path $root 'target/Noise-Windows-x64.zip'
$payload = @('Noise.exe', 'noise-probe.exe', 'noise-server.exe') | ForEach-Object {Join-Path $release $_}
Compress-Archive -LiteralPath ($payload + @($noticesPath)) -DestinationPath $portable -Force
$hashes = Join-Path $root 'target/SHA256SUMS.txt'
$rows = foreach ($path in @($output, $portable, $noticesPath)) {
    ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant() + '  ' + [IO.Path]::GetFileName($path))
}
[IO.File]::WriteAllLines($hashes, [string[]]$rows, [Text.UTF8Encoding]::new($false))
Write-Output $portable
Write-Output $hashes
