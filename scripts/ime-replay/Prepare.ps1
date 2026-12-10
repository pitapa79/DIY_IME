[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$WasmtimeDll,
    [string]$Cargo = 'cargo',
    [string]$Node = 'node',
    # Build the optimized binaries the shipped IME would use.
    [switch]$Release
)

$ErrorActionPreference = 'Stop'
if (!$IsWindows -or ![Environment]::Is64BitProcess) { throw 'Use x64 PowerShell 7 on Windows.' }
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$wasmtime = Get-Item -LiteralPath $WasmtimeDll
if ($wasmtime.PSIsContainer -or $wasmtime.Name -ne 'wasmtime.dll') {
    throw 'Pass the x64 Wasmtime C API wasmtime.dll.'
}
$buildRoot = Join-Path $repo 'target/ime-replay-build'
$fixtureParent = Join-Path $repo 'target/ime-replay-fixtures'
$bin = Join-Path $buildRoot $(if ($Release) { 'release' } else { 'debug' })
$profileArgs = @(if ($Release) { '--release' })
$fixtureVariable = $env:DIY_IME_STAGE_B_FIXTURE_PARENT

Push-Location -LiteralPath $repo
try {
    $commit = git rev-parse --verify HEAD
    if ($LASTEXITCODE -ne 0 -or $commit -notmatch '^[a-f0-9]{40}$') { throw 'Could not identify the checkout.' }
    $changes = @(git status --porcelain --untracked-files=normal)
    if ($LASTEXITCODE -ne 0 -or $changes.Count) { throw 'Prepare from a clean checkout so the manifest identifies the exact source.' }
    & $Cargo build --locked --workspace --target-dir $buildRoot @profileArgs
    if ($LASTEXITCODE -ne 0) { throw 'The workspace build failed.' }
    & $Cargo build --locked -p diy-ime2-tsf --example ime_replay_profile --target-dir $buildRoot @profileArgs
    if ($LASTEXITCODE -ne 0) { throw 'The replay profile helper build failed.' }

    New-Item -ItemType Directory -Path $fixtureParent -Force | Out-Null
    $env:DIY_IME_STAGE_B_FIXTURE_PARENT = $fixtureParent
    $fixtureArgs = @(
        'scripts/check-official-bootstrap.mjs'
        '--stage-b-fixture'
        (Join-Path $bin 'diy-ime2-node-manager.exe')
        (Join-Path $bin 'diy-ime2-external-host.exe')
        (Join-Path $bin 'diy-ime2-wasm-worker.exe')
        $wasmtime.FullName
        (Join-Path $repo 'distribution/official')
        (Join-Path $repo 'tests/contracts/execution_control.json')
    )
    $output = @(& $Node @fixtureArgs)
    $fixtureExit = $LASTEXITCODE
    $output | Write-Host
    if ($fixtureExit -ne 0) { throw 'The official synthetic Host checks failed.' }
    $prefix = 'Stage B Host configuration: '
    $configLine = @($output | Where-Object { $_.StartsWith($prefix) })
    if ($configLine.Count -ne 1) { throw 'The fixture did not report one Host configuration.' }
    $configuration = Get-Item -LiteralPath $configLine[0].Substring($prefix.Length)
    if ($configuration.Name -ne 'host.json' -or $configuration.Directory.Parent.FullName -ne $fixtureParent) {
        throw 'The generated Host configuration is outside the expected fixture directory.'
    }

    # The compiled official module, used by the Host only once the installer
    # has placed it in the administrator-only version directory.
    $hostExe = Join-Path $bin 'diy-ime2-external-host.exe'
    $compiled = Join-Path $configuration.Directory.FullName 'official-compiled.bin'
    if (Test-Path -LiteralPath $compiled) { Remove-Item -LiteralPath $compiled }
    & $hostExe --write-installed-code $configuration.FullName | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Writing the compiled official module failed.' }
    $paths = @{
        'official-compiled.bin'        = $compiled
        'diy_ime2_tsf.dll'               = Join-Path $bin 'diy_ime2_tsf.dll'
        'diy-ime2-tsf-test-profile.exe' = Join-Path $bin 'diy-ime2-tsf-test-profile.exe'
        'diy-ime2-external-host.exe'    = Join-Path $bin 'diy-ime2-external-host.exe'
        'ime_replay_profile.exe'       = Join-Path $bin 'examples/ime_replay_profile.exe'
        'ime-execution.json'           = $configuration.FullName
    }
    $files = @{}
    foreach ($name in $paths.Keys) {
        $item = Get-Item -LiteralPath $paths[$name]
        $files[$name] = @{ path = $item.FullName; sha256 = (Get-FileHash -LiteralPath $item.FullName).Hash }
    }
    $manifest = Join-Path $configuration.Directory.FullName 'replay-install.json'
    @{ commit = $commit; files = $files } | ConvertTo-Json -Depth 4 |
        Set-Content -LiteralPath $manifest -Encoding utf8
    [pscustomobject]@{ manifest = $manifest; sha256 = (Get-FileHash -LiteralPath $manifest).Hash; commit = $commit }
} finally {
    $env:DIY_IME_STAGE_B_FIXTURE_PARENT = $fixtureVariable
    Pop-Location
}
