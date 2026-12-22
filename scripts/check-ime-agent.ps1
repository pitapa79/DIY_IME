# Offline test: use only the installer's file helpers, never run registration or create a task.
$ErrorActionPreference = 'Stop'
$errors = $null
$installer = Join-Path $PSScriptRoot 'ime-replay/Install.ps1'
foreach ($script in @((Get-ChildItem "$PSScriptRoot/ime-replay/*.ps1").FullName) +
    @("$PSScriptRoot/ime-agent.ps1", "$PSScriptRoot/build-windows-distribution.ps1")) {
    $ast = [Management.Automation.Language.Parser]::ParseFile($script, [ref]$null, [ref]$errors)
    if ($errors) { throw $errors[0] }
    if ($script -eq $installer) {
        foreach ($fn in $ast.EndBlock.Statements | Where-Object { $_ -is [Management.Automation.Language.FunctionDefinitionAst] }) {
            if ($fn.Name -in 'Convert-AgentBundle','Get-TipFile','Read-BuildManifest','Read-Installation','Write-Installation','Test-PlainDirectory','Remove-OldVersions') {
                . ([scriptblock]::Create($fn.Extent.Text))
            }
        }
    }
}
function Assert-Rejected([scriptblock]$Operation) {
    try { & $Operation | Out-Null } catch { return }
    throw 'Unsafe input accepted.'
}
$test = Join-Path $PSScriptRoot "../target/agent-test-$([guid]::NewGuid().ToString('N'))"
$root = Join-Path $test 'agent'
$ownerFile = Join-Path $root 'installation.json'
$service = 'test-service'
$bundle = Join-Path $test 'source'
$manifest = Join-Path $bundle 'bundle-manifest.json'
$paths = @('DIY_IME2.exe','diy-ime2-tsf-test-profile.exe','bin/diy_ime2_tsf_stage_c.dll',
    'bin/diy-ime2-external-host.exe','bin/diy-ime2-desktop-editor.exe','bin/ime_replay_profile.exe',
    'runtime/node.exe','runtime/server.mjs','runtime/wasmtime.dll','notices/editor/@example/lib/LICENSE.md')
$entries = foreach ($name in $paths) {
    $file = Join-Path $bundle $name
    [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($file)) | Out-Null
    [IO.File]::WriteAllText($file, $name)
    @{ path=$name; sha256=(Get-FileHash -LiteralPath $file).Hash }
}
$doc = @{ formatVersion=1; sourceRepository='pitapa79/DIY_IME'; sourceCommit=('a'*40); files=$entries }
$doc | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $manifest
$ManifestSha256 = (Get-FileHash -LiteralPath $manifest).Hash
$build = Read-BuildManifest $manifest
if ((Get-TipFile $build) -ne 'bin/diy_ime2_tsf_stage_c.dll') { throw 'Wrong registration target.' }
foreach ($bad in '../escape','bin/../escape','bin/C:','/root','bin/nul.txt','bin\escape',
    'bin/diy_ime2_tsf_developer.dll','bundle-manifest.json','RUNTIME/Node.exe') {
    $doc.files = $entries + @(@{path=$bad})
    Assert-Rejected { Convert-AgentBundle $doc $manifest $ManifestSha256 }
}
$doc.files = @($entries | Select-Object -Skip 1)
Assert-Rejected { Convert-AgentBundle $doc $manifest $ManifestSha256 }
$files = @{}
foreach ($name in $build.present) { $files[$name] = $build.files[$name].sha256 }
$record = @{ service=$service; current=$build.version; versions=@{} }
$old = 'bbbbbbbbbbbb-12345678'
foreach ($version in $old,$build.version) {
    $directory = Join-Path $root $version
    [IO.Directory]::CreateDirectory($root) | Out-Null
    Copy-Item -LiteralPath $bundle -Destination $directory -Recurse
    $record.versions[$version] = @{ commit=$build.commit; files=$files }
}
Write-Installation $record
$installed = Read-Installation
Remove-OldVersions $installed $installed.current $old
if ($installed.versions.Count -ne 2) { throw 'Rollback version was removed.' }
$rollback = Read-BuildManifest (Join-Path $root "$old/bundle-manifest.json")
if ($rollback.version -ne $build.version) { throw 'Re-reading a staged bundle changed its identity.' }
Remove-OldVersions $installed $installed.current
if ($installed.versions.Count -ne 1 -or !(Test-Path -LiteralPath $directory)) { throw 'Incorrect cleanup.' }
Write-Installation $installed
[IO.File]::WriteAllText((Join-Path $directory 'runtime/node.exe'), 'changed')
Assert-Rejected { Read-Installation }
[IO.File]::WriteAllText((Join-Path $bundle 'runtime/node.exe'), 'changed')
Assert-Rejected { Read-BuildManifest $manifest }
[xml]$ui = Get-Content "$PSScriptRoot/../distribution/installer/Developer.wxs" -Raw
if ($ui.Wix.Package.UI.Dialog.Count -ne 3) { throw 'Missing setup dialogs.' }
'Agent manifest, isolation, cleanup, corruption and setup XML checks passed.'
