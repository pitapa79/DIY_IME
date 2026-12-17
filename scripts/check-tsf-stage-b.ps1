[CmdletBinding(DefaultParameterSetName = 'Regression')]
param(
    [Parameter(Mandatory)][string]$BuildDirectory,
    [Parameter(Mandatory)][string]$HostConfiguration,
    [string]$Cargo = 'cargo',
    [Parameter(Mandatory, ParameterSetName = 'Manual')][switch]$ManualApps,
    [Parameter(ParameterSetName = 'Manual')][switch]$CheckPrerequisites
)

$ErrorActionPreference = 'Stop'
$build = (Resolve-Path -LiteralPath $BuildDirectory).Path
$configuration = (Resolve-Path -LiteralPath $HostConfiguration).Path

if ($ManualApps) {
    $arguments = @{
        BuildDirectory = $build
        StageBHostConfiguration = $configuration
        Cargo = $Cargo
        FreshStaging = $true
        ManualUntilStopped = $true
        ManualOnly = $true
        CheckPrerequisites = $CheckPrerequisites
    }
    $hostProbe = Join-Path $build 'examples/ime_external_host_probe.exe'
    if (Test-Path -LiteralPath $hostProbe -PathType Leaf) {
        $arguments.HostProbeExecutable = $hostProbe
    }
    if (!$CheckPrerequisites) {
        'Use this single registration for all application checks of this build.'
        'Select the test IME in each app. After the final check, restore the original IME, close the test windows, and signal completion.'
    }
    & (Join-Path $PSScriptRoot 'check-tsf-stage-a-machine.ps1') @arguments
    return
}

$hostExecutable = Join-Path $build 'diy-ime2-external-host.exe'
if (!(Test-Path -LiteralPath $hostExecutable -PathType Leaf)) {
    throw "Missing the built IME Host at $hostExecutable."
}

$previousHost = $env:DIY_IME_TEST_HOST
$previousConfiguration = $env:DIY_IME_TEST_HOST_CONFIG
$previousEmptyCatalog = $env:DIY_IME_TEST_EMPTY_CATALOG_CONFIG
$scratch = [IO.Directory]::CreateTempSubdirectory('diy-ime-tsf-regression-').FullName
Push-Location -LiteralPath (Join-Path $PSScriptRoot '..')
try {
    $env:DIY_IME_TEST_HOST = $hostExecutable
    $env:DIY_IME_TEST_HOST_CONFIG = $configuration
    $env:DIY_IME_TEST_EMPTY_CATALOG_CONFIG = Join-Path $scratch 'host.json'
    $emptyCatalog = Get-Content -LiteralPath $configuration -Raw | ConvertFrom-Json
    $emptyCatalog.packageManager.dataRoot = Join-Path $scratch 'empty-catalog'
    $emptyCatalog | ConvertTo-Json -Depth 100 |
        Set-Content -LiteralPath $env:DIY_IME_TEST_EMPTY_CATALOG_CONFIG -Encoding utf8NoBOM

    & $Cargo test --locked -p diy-ime2-tsf -p diy-ime2-ime-host
    if ($LASTEXITCODE -ne 0) { throw 'The IME Host and TSF regression tests failed.' }

    foreach ($test in @(
        'host::tests::delayed_host_response_cannot_reach_the_next_document',
        'host::tests::clean_host_failure_recovers_only_on_a_new_request'
    )) {
        & $Cargo test --locked -p diy-ime2-tsf --lib -- --ignored --exact $test --nocapture
        if ($LASTEXITCODE -ne 0) { throw "The real Host regression test failed: $test" }
    }
    & $Cargo test --locked -p diy-ime2-ime-host --lib -- --ignored --exact external::tests::abrupt_host_exit_does_not_confirm_worker_recovery --nocapture
    if ($LASTEXITCODE -ne 0) { throw 'The abrupt Host exit test failed.' }
    & $Cargo test --locked -p diy-ime2-ime-host --lib -- --ignored --exact external::tests::official_graph_with_a_reading_returns_it_with_the_candidates --nocapture
    if ($LASTEXITCODE -ne 0) { throw 'The learning reading test failed (#414).' }
} finally {
    Pop-Location
    $env:DIY_IME_TEST_HOST = $previousHost
    $env:DIY_IME_TEST_HOST_CONFIG = $previousConfiguration
    $env:DIY_IME_TEST_EMPTY_CATALOG_CONFIG = $previousEmptyCatalog

    $owned = Get-Item -LiteralPath $scratch
    $tempRoot = (Get-Item -LiteralPath ([IO.Path]::GetTempPath())).FullName.TrimEnd('\', '/')
    if ($owned.FullName -ne $scratch -or $owned.Parent.FullName -ne $tempRoot -or
        $owned.Name -notlike 'diy-ime-tsf-regression-*' -or
        ($owned.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Unexpected regression directory: $scratch"
    }
    Remove-Item -LiteralPath $owned.FullName -Recurse
}
