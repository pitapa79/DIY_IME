# Fetch the pinned official llama.cpp CPU build, verify it, and place only the DLLs the
# inference worker may load in target/tools/llama-<release> (#310). The release and hashes
# are owned by crates/inference/src/pinned.rs. -ZipPath uses an archive already on disk.
param(
    [string]$ZipPath,
    [string]$OutputDirectory
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$pinned = Get-Content -LiteralPath (Join-Path $root 'crates/inference/src/pinned.rs') -Raw
$release = [regex]::Match($pinned, 'pub const RELEASE: &str = "([^"]+)"').Groups[1].Value
$zipName = [regex]::Match($pinned, 'pub const ZIP_NAME: &str = "([^"]+)"').Groups[1].Value
$zipHash = [regex]::Match($pinned, 'pub const ZIP_SHA256: &str = "([0-9a-f]{64})"').Groups[1].Value
$dlls = @{}
foreach ($match in [regex]::Matches($pinned, '\(\s*"([^"]+\.dll)",\s*"([0-9a-f]{64})",?\s*\)')) {
    $dlls[$match.Groups[1].Value] = $match.Groups[2].Value
}
if (-not $release -or -not $zipHash -or $dlls.Count -lt 4) { throw 'pinned.rs could not be read' }
if (-not $OutputDirectory) { $OutputDirectory = Join-Path $root "target/tools/llama-$release" }
$tools = Join-Path $root 'target/tools'
New-Item -ItemType Directory -Force -Path $tools | Out-Null
if (-not $ZipPath) {
    $ZipPath = Join-Path $tools $zipName
    if (-not (Test-Path -LiteralPath $ZipPath)) {
        $url = "https://github.com/ggml-org/llama.cpp/releases/download/$release/$zipName"
        Invoke-WebRequest -Uri $url -OutFile $ZipPath -UseBasicParsing
    }
}
if ((Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant() -ne $zipHash) {
    throw "llama.cpp archive hash mismatch: $ZipPath"
}
$staging = Join-Path $tools "llama-$release-staging"
if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Recurse -Force }
Expand-Archive -LiteralPath $ZipPath -DestinationPath $staging
if (Test-Path -LiteralPath $OutputDirectory) { Remove-Item -LiteralPath $OutputDirectory -Recurse -Force }
New-Item -ItemType Directory -Force -Path $OutputDirectory | Out-Null
foreach ($name in $dlls.Keys) {
    $source = Join-Path $staging $name
    if (-not (Test-Path -LiteralPath $source)) { throw "missing pinned library: $name" }
    if ((Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.ToLowerInvariant() -ne $dlls[$name]) {
        throw "pinned library hash mismatch: $name"
    }
    Copy-Item -LiteralPath $source -Destination (Join-Path $OutputDirectory $name)
}
Get-ChildItem -LiteralPath $staging -Filter 'LICENSE*' | Copy-Item -Destination $OutputDirectory
Remove-Item -LiteralPath $staging -Recurse -Force
Write-Output $OutputDirectory
