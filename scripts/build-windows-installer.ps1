param(
    [Parameter(Mandatory)][string]$DistributionDirectory,
    [Parameter(Mandatory)][string]$OutputFile,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{40}$')][string]$SourceCommit,
    [Parameter(Mandatory)][ValidatePattern('^(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,4})$')]
    [string]$Version,
    [string]$Wix = 'wix',
    [switch]$AcceptWixEula,
    [switch]$RollbackFixture
)

$ErrorActionPreference = 'Stop'
if (!$AcceptWixEula) {
    throw 'Review the WiX v7 terms at https://docs.firegiant.com/wix/osmf/ before using -AcceptWixEula.'
}
$parts = [version]$Version
if ($parts.Major -gt 255 -or $parts.Minor -gt 255 -or $parts.Build -gt 65535) {
    throw 'MSI versions must fit the Windows Installer major, minor, and build fields.'
}
$distribution = (Resolve-Path -LiteralPath $DistributionDirectory).Path
$output = [IO.Path]::GetFullPath($OutputFile)
$receiptPath = [IO.Path]::ChangeExtension($output, '.json')
if ([IO.Path]::GetExtension($output) -ine '.msi' -or
    (Test-Path -LiteralPath $output) -or (Test-Path -LiteralPath $receiptPath)) {
    throw 'Choose a new .msi output path with no existing provenance receipt.'
}
$parent = Split-Path -Parent $output
if (!(Test-Path -LiteralPath $parent -PathType Container)) { throw 'Create the MSI output directory first.' }
if ($RollbackFixture -and [IO.Path]::GetFileName($output) -ne 'DIY_IME_Developer_rollback_fixture.msi') {
    throw 'Use the dedicated rollback-fixture filename for the deliberately failing test package.'
}

$expectedWix = '7.0.1'
$wixVersion = & $Wix --version
if ($LASTEXITCODE -ne 0 -or "$wixVersion" -notmatch "^$([regex]::Escape($expectedWix))(?:\+|$)") {
    throw "WiX $expectedWix is required."
}

$stage = Join-Path $parent ('.diy-ime-installer-' + [guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($stage) | Out-Null
$payload = Join-Path $stage 'Payload.wxs'
node (Join-Path $PSScriptRoot 'write-windows-installer-payload.mjs') $distribution $payload --source-commit $SourceCommit
if ($LASTEXITCODE -ne 0) { throw 'The installer payload did not pass verification.' }

$manifest = Join-Path $distribution 'bundle-manifest.json'
$manifestHash = (Get-FileHash -LiteralPath $manifest -Algorithm SHA256).Hash.ToLowerInvariant()
$kind = if ($RollbackFixture) { 'developer-windows-x64-rollback-fixture' } else { 'developer-windows-x64' }
$productIdentity = "DIY IME Developer MSI/$Version/$SourceCommit/$manifestHash"
if ($RollbackFixture) { $productIdentity += '/rollback-fixture' }
$productHash = [Security.Cryptography.SHA256]::HashData(
    [Text.Encoding]::UTF8.GetBytes($productIdentity))
$productCode = [guid]::new([byte[]]$productHash[0..15]).ToString('B')
$stagedMsi = Join-Path $stage 'DIY_IME_Developer_x64.msi'
$project = Join-Path $PSScriptRoot '../distribution/installer/Developer.wxs'
$wixArgs = @('build', '-acceptEula', 'wix7', '-arch', 'x64')
if ($RollbackFixture) { $wixArgs += @('-d', 'RollbackFixture=1') }
$wixArgs += @('-d', "Payload=$distribution",
    '-d', "Version=$Version", '-d', "ProductCode=$productCode", '-out', $stagedMsi, $project, $payload)
& $Wix @wixArgs
if ($LASTEXITCODE -ne 0) { throw 'WiX failed to build or validate the developer MSI.' }

$receipt = [ordered]@{
    formatVersion = 1
    distribution = $kind
    sourceCommit = $SourceCommit
    version = $Version
    wixVersion = "$wixVersion"
    productCode = $productCode
    payloadManifestSha256 = $manifestHash
    installerSha256 = (Get-FileHash -LiteralPath $stagedMsi -Algorithm SHA256).Hash.ToLowerInvariant()
}
$stagedReceipt = Join-Path $stage 'installer.json'
$receipt | ConvertTo-Json | Set-Content -LiteralPath $stagedReceipt -Encoding utf8
[IO.File]::Move($stagedMsi, $output)
[IO.File]::Move($stagedReceipt, $receiptPath)
Write-Output "Developer installer: $output"
Write-Output "Installer SHA256: $($receipt.installerSha256)"
