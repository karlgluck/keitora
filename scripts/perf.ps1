# Rerun every GPUI perf baseline and fail on a regression (see tools/keitora-perf/README.md).
#
#   pwsh scripts/perf.ps1                      # all mock suites, 5 runs each
#   pwsh scripts/perf.ps1 --only 'board,rail-drag' --runs 3
#   pwsh scripts/perf.ps1 --update-baselines
#   pwsh scripts/perf.ps1 --live scale-home --scale-home D:/scratch/scale   # needs the go-ahead
#   pwsh scripts/perf.ps1 --load cpu:2xcores --confirm-quiet --out D:/scratch/loaded  # quiet machine only
#
# Runs under pwsh on Windows, macOS and Linux. Builds the harness (release, perf feature),
# the perf runner and the load generator in one cargo call (with keitora-test-home when
# --churn is given), and for a --live run the test rex server (keitora-rex's fake-rex
# example), then runs the runner (keitora-perf, with .exe on Windows only) with these
# arguments, passed through unchanged (a --load profile's `:` included). keitora-perf, never
# this script, starts and stops the load and the test rex server. Exit: 0 pass, 1
# regression, 2 broken run or bad usage; a failed build passes cargo's code through.

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$exe = if ($env:OS -eq 'Windows_NT') { '.exe' } else { '' }

# Windows can't replace a running exe, and elsewhere a stray instance skews the numbers.
# 'keitora-harness' is 15 characters, the Linux process-name limit, so the -Name match is
# not truncated. A running Keitora (keitora-app) is the user's and doesn't block a run.
$running = @(Get-Process -Name 'keitora-harness' -ErrorAction SilentlyContinue)
if ($running.Count -gt 0) {
    $pids = ($running | ForEach-Object { $_.Id }) -join ', '
    Write-Error "keitora-harness is running (PID $pids); close it first." -ErrorAction Continue
    exit 2
}

# Called from PowerShell, an unquoted `--only board,rail-drag` arrives as an array,
# which would reach the harness as separate arguments: join it back with commas.
$passed = @(foreach ($a in $args) {
    if ($a -is [array]) { $a -join ',' } else { "$a" }
})

# --churn runs keitora-test-home beside every app run: build it too.
$packages = @('-p', 'keitora-harness', '-p', 'keitora-perf', '-p', 'keitora-loadgen')
if (@($passed | Where-Object { $_ -eq '--churn' -or $_ -like '--churn=*' }).Count -gt 0) {
    $packages += @('-p', 'keitora-test-home')
}

# A --live run (`--live X` or `--live=X`) puts its sessions on the test rex server unless
# --rex-endpoint names a running one: build it beside the runner, where it is looked for.
$live = @($passed | Where-Object { $_ -eq '--live' -or $_ -like '--live=*' }).Count -gt 0

$code = 0
Push-Location $root
try {
    cargo build --release @packages --features keitora-harness/perf
    $code = $LASTEXITCODE
    if ($code -eq 0 -and $live) {
        cargo build --release -p keitora-rex --features test-support --example fake-rex
        $code = $LASTEXITCODE
    }
    if ($code -eq 0) {
        & (Join-Path $root "target/release/keitora-perf$exe") @passed
        $code = $LASTEXITCODE
    }
}
finally {
    Pop-Location
}
exit $code
