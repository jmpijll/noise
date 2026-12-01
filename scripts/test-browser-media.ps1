param(
    [switch]$SelfTest,
    [string]$Browser = 'auto',
    [switch]$Headed,
    [string]$ServerBin,
    [string]$ContainerImage,
    [string]$CodecProbeBin,
    [string]$FfmpegBin,
    [string]$ApiUrl,
    [string]$TlsCert,
    [string]$CredentialsA,
    [string]$CredentialsB,
    [int]$Channel = 2,
    [string]$RtcIp,
    [int]$SampleMs = 2500,
    [int]$CloseTimeoutMs = 12000,
    [ValidateSet('', 'remove_member', 'sign_out', 'skip')][string]$RevokeMode = '',
    [switch]$NativeAv1,
    [switch]$LiveNativeShare,
    [switch]$CodecFallback,
    [switch]$GpuRendition,
    [int]$Av1Track = 21,
    [string]$Av1Ivf,
    [int]$VideoBudgetKbps,
    [switch]$KeepMdns,
    [switch]$Json
)
$ErrorActionPreference = 'Stop'

$node = Get-Command node -ErrorAction SilentlyContinue
if (-not $node) {
    throw 'Node.js (v22+ with built-in WebSocket) is required to run scripts/test-browser-media.mjs.'
}

$script = Join-Path $PSScriptRoot 'test-browser-media.mjs'
$cliArgs = @($script, '--browser', $Browser, '--channel', "$Channel", '--sample-ms', "$SampleMs", '--close-timeout-ms', "$CloseTimeoutMs")
if ($SelfTest) { $cliArgs += '--self-test' }
if ($Headed) { $cliArgs += '--headed' }
if ($ServerBin) { $cliArgs += @('--server-bin', $ServerBin) }
if ($ContainerImage) { $cliArgs += @('--container-image', $ContainerImage) }
if ($CodecProbeBin) { $cliArgs += @('--codec-probe-bin', $CodecProbeBin) }
if ($FfmpegBin) { $cliArgs += @('--ffmpeg-bin', $FfmpegBin) }
if ($ApiUrl) { $cliArgs += @('--api-url', $ApiUrl) }
if ($TlsCert) { $cliArgs += @('--tls-cert', $TlsCert) }
if ($CredentialsA) { $cliArgs += @('--credentials-a', $CredentialsA) }
if ($CredentialsB) { $cliArgs += @('--credentials-b', $CredentialsB) }
if ($RtcIp) { $cliArgs += @('--rtc-ip', $RtcIp) }
if ($RevokeMode) { $cliArgs += @('--revoke-mode', $RevokeMode) }
if ($NativeAv1) { $cliArgs += '--native-av1' }
if ($LiveNativeShare) { $cliArgs += '--live-native-share' }
if ($CodecFallback) { $cliArgs += '--codec-fallback' }
if ($GpuRendition) { $cliArgs += '--gpu-rendition' }
if ($NativeAv1 -or $LiveNativeShare -or $GpuRendition) { $cliArgs += @('--av1-track', "$Av1Track") }
if ($Av1Ivf) { $cliArgs += @('--av1-ivf', $Av1Ivf) }
if ($PSBoundParameters.ContainsKey('VideoBudgetKbps')) { $cliArgs += @('--video-budget-kbps', "$VideoBudgetKbps") }
if ($KeepMdns) { $cliArgs += '--keep-mdns' }
if ($Json) { $cliArgs += '--json' }

& $node.Source @cliArgs
exit $LASTEXITCODE
