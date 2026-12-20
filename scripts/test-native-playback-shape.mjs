// Unit checks for scripts/test-native-playback.ps1 -ShapeRttMs validation and shared-link shaping.
// Runs without GPU, Docker, cargo or external network access.
import assert from 'node:assert/strict';
import test from 'node:test';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const PLAYBACK_SCRIPT = path.join(SCRIPT_DIR, 'test-native-playback.ps1');

function runPwsh(command) {
  return execFileSync('pwsh', ['-NoProfile', '-NonInteractive', '-Command', command], {
    encoding: 'utf8',
    timeout: 15000,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
}

test('test-native-playback.ps1 parses cleanly and computes shared-link netem config accurately', () => {
  const ps = `
$ErrorActionPreference = 'Stop'
$scriptPath = ${JSON.stringify(PLAYBACK_SCRIPT)}
$tokens = $null
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($scriptPath, [ref]$tokens, [ref]$errors)
if ($errors.Count -gt 0) {
    throw "Parse errors: $(($errors | ForEach-Object { $_.Message }) -join '; ')"
}
$fnAst = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'New-SharedLinkConfig' }, $true)
if ($null -eq $fnAst) { throw 'New-SharedLinkConfig function not found' }
. ([scriptblock]::Create($fnAst.Extent.Text))

$defaultCfg = New-SharedLinkConfig -Mbps 25 -SourceCount 2 -ViewerCount 1
$targets = foreach ($rtt in 0, 20, 50, 80, 120, 1000) {
    New-SharedLinkConfig -Mbps 25 -SourceCount 2 -ViewerCount 1 -ShapeRttMs $rtt
}
$mixedCfg = New-SharedLinkConfig -Mbps 25 -SourceCount 2 -ViewerCount 2 -ShapeRttMs 80 -MixedHdr
$singleCfg = New-SharedLinkConfig -Mbps 50 -SourceCount 1 -ViewerCount 1 -ShapeRttMs 120

$invalidErrors = @{}
foreach ($bad in @('25', '-2', '1002')) {
    try {
        $null = New-SharedLinkConfig -Mbps 25 -SourceCount 2 -ViewerCount 1 -ShapeRttMs ([int]$bad)
        $invalidErrors[$bad] = $null
    } catch {
        $invalidErrors[$bad] = $_.Exception.Message
    }
}

[pscustomobject]@{
    parse_errors = $errors.Count
    default_cfg = $defaultCfg
    targets = $targets
    mixed_cfg = $mixedCfg
    single_cfg = $singleCfg
    invalid_errors = $invalidErrors
} | ConvertTo-Json -Depth 8
`;
  const data = JSON.parse(runPwsh(ps));
  assert.equal(data.parse_errors, 0);

  // Default -ShapeLink preserves exact 10 ms/leg (20 ms two-leg emulated delay) and 62500 kbit cap.
  assert.equal(data.default_cfg.delay_ms_per_leg, 10);
  assert.equal(data.default_cfg.emulated_round_trip_delay_ms, 20);
  assert.equal(data.default_cfg.ingress_kbps, 62500);
  assert.equal(data.default_cfg.egress_kbps, 62500);
  assert.equal(data.default_cfg.report.delay_ms_per_leg, 10);
  assert.equal(data.default_cfg.report.emulated_round_trip_delay_ms, 20);
  assert.equal(data.default_cfg.report.per_direction_kbps, 62500);
  assert.ok(data.default_cfg.rules.includes('tc qdisc replace dev eth0 root netem delay 10ms limit 4096 rate 62500kbit'));
  assert.ok(data.default_cfg.rules.includes('tc qdisc replace dev noise-ifb root netem delay 10ms limit 4096 rate 62500kbit'));

  // Target RTT sweep including RC17 readiness targets (20, 50, 80, 120 ms) and range bounds (0, 1000 ms).
  const expectedRtts = [0, 20, 50, 80, 120, 1000];
  assert.equal(data.targets.length, expectedRtts.length);
  for (let i = 0; i < expectedRtts.length; i++) {
    const rtt = expectedRtts[i];
    const leg = rtt / 2;
    const cfg = data.targets[i];
    assert.equal(cfg.delay_ms_per_leg, leg);
    assert.equal(cfg.emulated_round_trip_delay_ms, rtt);
    assert.equal(cfg.report.delay_ms_per_leg, leg);
    assert.equal(cfg.report.emulated_round_trip_delay_ms, rtt);
    assert.ok(cfg.rules.includes(`tc qdisc replace dev eth0 root netem delay ${leg}ms limit 4096 rate 62500kbit`));
    assert.ok(cfg.rules.includes(`tc qdisc replace dev noise-ifb root netem delay ${leg}ms limit 4096 rate 62500kbit`));
    for (const key of Object.keys(cfg.report)) {
      assert.doesNotMatch(key, /^rtt_ms$|measured_rtt/i, `unexpected measured-RTT-like key: ${key}`);
    }
  }

  // MixedHdr uses 2x egress cap and omits per_direction_kbps while applying the same per-leg delay.
  assert.equal(data.mixed_cfg.ingress_kbps, 62500);
  assert.equal(data.mixed_cfg.egress_kbps, 125000);
  assert.equal(data.mixed_cfg.delay_ms_per_leg, 40);
  assert.equal(data.mixed_cfg.emulated_round_trip_delay_ms, 80);
  assert.equal('per_direction_kbps' in data.mixed_cfg.report, false);
  assert.ok(data.mixed_cfg.rules.includes('tc qdisc replace dev eth0 root netem delay 40ms limit 4096 rate 125000kbit'));
  assert.ok(data.mixed_cfg.rules.includes('tc qdisc replace dev noise-ifb root netem delay 40ms limit 4096 rate 62500kbit'));

  // Single-source 50 Mbps at 120 ms emulated RTT -> 60 ms per leg, 62500 kbit.
  assert.equal(data.single_cfg.ingress_kbps, 62500);
  assert.equal(data.single_cfg.egress_kbps, 62500);
  assert.equal(data.single_cfg.delay_ms_per_leg, 60);
  assert.equal(data.single_cfg.emulated_round_trip_delay_ms, 120);
  assert.ok(data.single_cfg.rules.includes('tc qdisc replace dev eth0 root netem delay 60ms limit 4096 rate 62500kbit'));

  // Invalid values fail closed inside the helper.
  assert.match(data.invalid_errors['25'], /even integer/i);
  assert.ok(data.invalid_errors['-2']);
  assert.ok(data.invalid_errors['1002']);
});

test('test-native-playback.ps1 CLI validates -ShapeRttMs before touching Docker or builds', () => {
  // Direct -File invocation exits non-zero when -ShapeRttMs is passed without -ShapeLink.
  assert.throws(
    () => execFileSync('pwsh', ['-NoProfile', '-NonInteractive', '-File', PLAYBACK_SCRIPT, '-ShapeRttMs', '50'], {
      encoding: 'utf8',
      timeout: 15000,
      stdio: ['ignore', 'pipe', 'pipe'],
    }),
    (err) => {
      assert.notEqual(err.status, 0);
      assert.match(`${err.stdout}\n${err.stderr}`, /-ShapeRttMs requires -ShapeLink\./);
      return true;
    },
  );

  const missingBin = path.join(SCRIPT_DIR, '__nonexistent_noise_probe__.exe');
  const ps = `
$ErrorActionPreference = 'Stop'
$scriptPath = ${JSON.stringify(PLAYBACK_SCRIPT)}
$missingBin = ${JSON.stringify(missingBin)}
$cases = @(
    @{ name = 'without_shape_link'; args = @{ ShapeRttMs = 50 } },
    @{ name = 'with_per_member'; args = @{ PerMemberLink = $true; ShapeRttMs = 50 } },
    @{ name = 'both_link_modes'; args = @{ PerMemberLink = $true; ShapeLink = $true; ShapeRttMs = 50 } },
    @{ name = 'with_allocation_step'; args = @{ AllocationStep = $true; ShapeRttMs = 50 } },
    @{ name = 'with_uplink_step'; args = @{ UplinkStep = $true; ShapeRttMs = 50 } },
    @{ name = 'odd_rtt'; args = @{ ShapeLink = $true; ShapeRttMs = 25 } },
    @{ name = 'negative_rtt'; args = @{ ShapeLink = $true; ShapeRttMs = -2 } },
    @{ name = 'excessive_rtt'; args = @{ ShapeLink = $true; ShapeRttMs = 1002 } },
    @{ name = 'default_unshaped'; args = @{ NoBuild = $true; ProbeBin = $missingBin } },
    @{ name = 'default_shaped'; args = @{ ShapeLink = $true; NoBuild = $true; ProbeBin = $missingBin } },
    @{ name = 'valid_0'; args = @{ ShapeLink = $true; ShapeRttMs = 0; NoBuild = $true; ProbeBin = $missingBin } },
    @{ name = 'valid_20'; args = @{ ShapeLink = $true; ShapeRttMs = 20; NoBuild = $true; ProbeBin = $missingBin } },
    @{ name = 'valid_50'; args = @{ ShapeLink = $true; ShapeRttMs = 50; NoBuild = $true; ProbeBin = $missingBin } },
    @{ name = 'valid_80'; args = @{ ShapeLink = $true; ShapeRttMs = 80; NoBuild = $true; ProbeBin = $missingBin } },
    @{ name = 'valid_120'; args = @{ ShapeLink = $true; ShapeRttMs = 120; NoBuild = $true; ProbeBin = $missingBin } }
)
$results = [ordered]@{}
foreach ($c in $cases) {
    $params = $c.args
    try {
        & $scriptPath @params | Out-Null
        $results[$c.name] = 'NO_ERROR'
    } catch {
        $results[$c.name] = $_.Exception.Message
    }
}
$results | ConvertTo-Json -Depth 4
`;
  const results = JSON.parse(runPwsh(ps));
  assert.match(results.without_shape_link, /-ShapeRttMs requires -ShapeLink\./);
  assert.match(results.with_per_member, /-ShapeRttMs requires -ShapeLink\./);
  assert.match(results.both_link_modes, /Select a shared link or independent per-member links\./);
  assert.match(results.with_allocation_step, /-ShapeRttMs requires -ShapeLink\./);
  assert.match(results.with_uplink_step, /-ShapeRttMs requires -ShapeLink\./);
  assert.match(results.odd_rtt, /-ShapeRttMs must be an even integer/i);
  assert.match(results.negative_rtt, /ValidateRange|less than|ShapeRttMs/i);
  assert.match(results.excessive_rtt, /ValidateRange|greater than|ShapeRttMs/i);

  // All valid unshaped and shaped invocations clear parameter validation and reach probe path resolution.
  for (const okCase of ['default_unshaped', 'default_shaped', 'valid_0', 'valid_20', 'valid_50', 'valid_80', 'valid_120']) {
    assert.match(results[okCase], /noise-probe executable not found/, `${okCase}: ${results[okCase]}`);
  }
});
