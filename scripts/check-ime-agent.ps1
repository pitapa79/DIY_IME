# Offline test: use only the installer's file helpers, never run registration or create a task.
$ErrorActionPreference = 'Stop'
$errors = $null
$installer = Join-Path $PSScriptRoot 'ime-replay/Install.ps1'
foreach ($script in @((Get-ChildItem "$PSScriptRoot/ime-replay/*.ps1").FullName) +
    @("$PSScriptRoot/ime-agent.ps1", "$PSScriptRoot/build-windows-distribution.ps1")) {
    $ast = [Management.Automation.Language.Parser]::ParseFile($script, [ref]$null, [ref]$errors)
    if ($errors) { throw $errors[0] }
    if ($script -like '*Register-UpdateTask.ps1') {
        $archiveHelper = $ast.EndBlock.Statements | Where-Object { $_.Name -eq 'Get-UpdaterArchive' }
        . ([scriptblock]::Create($archiveHelper.Extent.Text))
    }
    if ($script -eq $installer) {
        foreach ($fn in $ast.EndBlock.Statements | Where-Object { $_ -is [Management.Automation.Language.FunctionDefinitionAst] }) {
            if ($fn.Name -in 'Convert-AgentBundle','Get-TipFile','Read-BuildManifest','Read-Installation','Write-Installation','Test-PlainDirectory','Remove-OldVersions','Stage-VerifiedBuild','Switch-RegisteredBuild') {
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
$updaterFixture = Join-Path $test 'updater'
[IO.Directory]::CreateDirectory((Join-Path $updaterFixture 'pwsh')) | Out-Null
if (Get-UpdaterArchive $updaterFixture) { throw 'Unexpected archive for a clean updater.' }
[IO.File]::WriteAllText((Join-Path $updaterFixture 'Install.stage-b-backup.ps1'), 'fixture')
$archive = Get-UpdaterArchive $updaterFixture
if (!$archive -or !$archive.StartsWith("$updaterFixture.saved-")) { throw 'Updater backup would be lost.' }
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
# Exercise the same version switch against a process-local value, never HKLM.
$serverKey = "Env:DIY_IME_TEST_$([guid]::NewGuid().ToString('N'))"
$doc.files = $entries
$doc.sourceCommit = 'c' * 40
$doc | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $manifest
$ManifestSha256 = (Get-FileHash -LiteralPath $manifest).Hash
$next = Read-BuildManifest $manifest
$newDirectory = Stage-VerifiedBuild $installed $next
$newDll = Join-Path $newDirectory (Get-TipFile $next)
Switch-RegisteredBuild $installed $next $newDll
$installed = Read-Installation
if ($installed.current -ne $next.version -or $installed.previous -ne $build.version -or
    (Get-Item -LiteralPath $serverKey).Value -ne $newDll) { throw 'Update switch failed.' }
$prior = Join-Path $root "$($installed.previous)/bundle-manifest.json"
$ManifestSha256 = (Get-FileHash -LiteralPath $prior).Hash
$backup = Read-BuildManifest $prior
$restored = Stage-VerifiedBuild $installed $backup
$priorDll = Join-Path $restored (Get-TipFile $backup)
Switch-RegisteredBuild $installed $backup $priorDll
$installed = Read-Installation
if ($installed.current -ne $build.version -or $installed.previous -ne $next.version -or
    (Get-Item -LiteralPath $serverKey).Value -ne $priorDll) { throw 'Rollback switch failed.' }
& {
    $ownerFile = Join-Path $test 'absent/installation.json'
    Assert-Rejected { Switch-RegisteredBuild $installed $next $newDll }
}
if ((Get-Item -LiteralPath $serverKey).Value -ne $priorDll -or (Read-Installation).current -ne $build.version) {
    throw 'Failed update did not restore the original registration.'
}
$ManifestSha256 = (Get-FileHash -LiteralPath $manifest).Hash
[IO.File]::WriteAllText((Join-Path $directory 'runtime/node.exe'), 'changed')
Assert-Rejected { Read-Installation }
[IO.File]::WriteAllText((Join-Path $bundle 'runtime/node.exe'), 'changed')
Assert-Rejected { Read-BuildManifest $manifest }
[xml]$ui = Get-Content "$PSScriptRoot/../distribution/installer/Developer.wxs" -Raw
if ($ui.Wix.Package.UI.Dialog.Count -ne 3) { throw 'Missing setup dialogs.' }
$progress = $ui.Wix.Package.UI.Dialog | Where-Object Id -eq 'SetupProgress'
if (!($progress.Control | Where-Object { $_.Id -eq 'Working' -and $_.TabSkip -eq 'no' })) {
    throw 'The modeless progress dialog needs a tab stop (WIX0052).'
}
'Agent manifest, update, rollback, write failure recovery, cleanup, corruption and setup XML checks passed.'
