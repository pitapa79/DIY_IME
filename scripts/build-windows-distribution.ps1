param(
 [Parameter(Mandatory=$true)][string]$OutputDirectory,
 [Parameter(Mandatory=$true)][string]$NodeRuntimeRoot,
 [Parameter(Mandatory=$true)][string]$WasmtimeRoot,
 [string]$SourceCommit,
 # Optional local inference runtime (#310): target/tools/llama-<release> from scripts/fetch-llama-cpp.ps1.
 [string]$LlamaRuntimeRoot,
 [string]$Cargo='cargo',
 [switch]$IncludeDeveloperTsf,
 [switch]$IncludeAgentIme,
 [string]$AgentDesktopBundle,
 [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$DesktopManifestSha256,
 [switch]$IncludeStageCImeTest
)
$ErrorActionPreference='Stop'
if ($IncludeAgentIme -and ($IncludeDeveloperTsf -or $IncludeStageCImeTest)) { throw 'Select one TSF registration identity' }
if ($IncludeAgentIme -and !$SourceCommit) { throw 'Agent builds require -SourceCommit.' }
if ($IncludeDeveloperTsf -and $IncludeStageCImeTest) { throw 'Select one TSF registration identity' }
$root=[IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if ($AgentDesktopBundle) {
 if (!$IncludeAgentIme -or !$DesktopManifestSha256) { throw 'Desktop reuse requires an Agent build and trusted manifest hash.' }
 $AgentDesktopBundle=(Resolve-Path -LiteralPath $AgentDesktopBundle).Path
 $desktopReceipt=Join-Path $AgentDesktopBundle 'bundle-manifest.json'
 if ((Get-FileHash -LiteralPath $desktopReceipt).Hash -ne $DesktopManifestSha256) { throw 'Unexpected desktop manifest.' }
 $desktopSource=(Get-Content -LiteralPath $desktopReceipt -Raw | ConvertFrom-Json).sourceCommit
 if ($desktopSource -cnotmatch '^[a-f0-9]{40}$') { throw 'Missing desktop revision.' }
 & git -C $root diff --quiet $desktopSource -- dev/desktop-editor-probe distribution/third-party/desktop
 if ($LASTEXITCODE -ne 0) { throw 'Desktop sources or notices differ. Rebuild using MSVC.' }
}
$node=Join-Path $NodeRuntimeRoot 'node.exe'
$dll=Join-Path $WasmtimeRoot 'lib/wasmtime.dll'
if((Get-FileHash -LiteralPath $node -Algorithm SHA256).Hash.ToLowerInvariant() -ne 'd702daa815eabbff763c7d3808e235cf031cf2ca70211b56847bc72f51e240e5'){throw 'Pinned Node24.22.1 Windows x64 executable differs'}
if((Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash.ToLowerInvariant() -ne 'fa7fdafc1dcb98ff20acd6ea480f305b90b7a8f518cb35110904ef345517e4ef'){throw 'Pinned Wasmtime50.0.1 Windows C API differs'}
if($SourceCommit -and $SourceCommit -notmatch '^[0-9a-f]{40}$'){throw 'Full source commit required'}
$llama=$null
if($LlamaRuntimeRoot){
 $pinned=[IO.File]::ReadAllText((Join-Path $root 'crates/inference/src/pinned.rs'))
 $release=[regex]::Match($pinned,'pub const RELEASE: &str = "([^"]+)"').Groups[1].Value
 $llama=@{release=$release;dlls=@{}}
 foreach($m in [regex]::Matches($pinned,'\(\s*"([^"]+\.dll)",\s*"([0-9a-f]{64})",?\s*\)')){
  $path=Join-Path $LlamaRuntimeRoot $m.Groups[1].Value
  if((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant() -ne $m.Groups[2].Value){throw ('Pinned llama.cpp library differs: '+$m.Groups[1].Value)}
  $llama.dlls[$m.Groups[1].Value]=$path
 }
 if($llama.dlls.Count -lt 4){throw 'Pinned llama.cpp table could not be read'}
}
$out=[IO.Path]::GetFullPath($OutputDirectory)
$parent=[IO.Path]::GetDirectoryName($out)
if(-not(Test-Path -LiteralPath $parent -PathType Container)){throw 'Create the selected output parent first'}
$parent=(Get-Item -LiteralPath $parent).FullName
$out=Join-Path $parent ([IO.Path]::GetFileName($out))
if(Test-Path -LiteralPath $out){throw 'Output already exists; refusing overwrite'}
$archive=$out+'.zip'
if(Test-Path -LiteralPath $archive){throw 'Output archive already exists'}
$stage=Join-Path $parent ('.diyime-bundle-'+[Guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($stage)|Out-Null
$vars=@('CARGO_TARGET_DIR','RUSTFLAGS','CARGO_ENCODED_RUSTFLAGS','VITE_DISTRIBUTION')
$saved=@{};foreach($v in $vars){$saved[$v]=[Environment]::GetEnvironmentVariable($v,'Process')}
try{
 Push-Location $root
 try{
  $metadata=& $Cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
  if($LASTEXITCODE -ne 0){throw 'Cargo metadata failed'}
  $target=Join-Path $metadata.target_directory 'windows-distribution'
  $env:CARGO_TARGET_DIR=$target
  $flags=@('--remap-path-prefix='+$root+'=source')
  $cargoSourceHome=if($env:CARGO_HOME){$env:CARGO_HOME}else{Join-Path ([Environment]::GetFolderPath('UserProfile')) '.cargo'}
  $flags+=('--remap-path-prefix='+(Join-Path $cargoSourceHome 'registry')+'=registry')
  $env:RUSTFLAGS=$null;$env:CARGO_ENCODED_RUSTFLAGS=$flags -join [char]31
  & $Cargo build --locked --release --bin diy-ime2-app --bin diy-ime2-wasm-worker --bin diy-ime2-node-manager --bin diy-ime2-external-host --bin diy-ime2 --bin diy-ime2-inference-worker
  if($LASTEXITCODE -ne 0){throw 'Release application build failed'}
  if ($IncludeAgentIme) {
   & $Cargo build --locked --release --features agent-editor --bin diy-ime2-app
   if ($LASTEXITCODE -ne 0) { throw 'Agent editor build failed' }
   & $Cargo build --locked --release -p diy-ime2-tsf --features agent-ime --lib --bin diy-ime2-tsf-test-profile --example ime_replay_profile
   if ($LASTEXITCODE -ne 0) { throw 'Agent TSF build failed' }
  }
  if ($IncludeStageCImeTest) {
   & $Cargo build --locked --release -p diy-ime2-tsf --lib
   if ($LASTEXITCODE -ne 0) { throw 'Stage C TSF test DLL build failed' }
  }
  if ($IncludeDeveloperTsf) {
   & $Cargo build --locked --release -p diy-ime2-tsf --features developer-installer --lib --bin diy-ime2-tsf-test-profile
   if ($LASTEXITCODE -ne 0) { throw 'Developer TSF DLL and registration tool build failed' }
  }
  if ($AgentDesktopBundle) {
   & $node --input-type=module -e "import {verifyWindowsDistribution} from './scripts/verify-windows-distribution.mjs'; verifyWindowsDistribution(process.argv[1], {sourceCommit:process.argv[2]})" $AgentDesktopBundle $desktopSource
   if ($LASTEXITCODE -ne 0) { throw 'Invalid desktop distribution.' }
  } else {
  $desktopManifest = Join-Path $root 'dev/desktop-editor-probe/Cargo.toml'
  $desktopTarget = 'x86_64-pc-windows-msvc'
  $desktopToolchain = '+1.92.0-x86_64-pc-windows-msvc'
  $env:CARGO_ENCODED_RUSTFLAGS = ($flags + '-Ctarget-feature=+crt-static') -join [char]31
  & $Cargo $desktopToolchain build --locked --release --manifest-path $desktopManifest --target $desktopTarget --no-default-features --bin diy-ime2-desktop-editor
  if ($LASTEXITCODE -ne 0) { throw 'Release desktop Editor build failed' }
  $desktopMetadata = & $Cargo $desktopToolchain metadata --locked --format-version 1 --manifest-path $desktopManifest --filter-platform $desktopTarget --no-default-features | ConvertFrom-Json
  if ($LASTEXITCODE -ne 0) { throw 'Desktop Editor dependency metadata failed' }
  }
  $env:VITE_DISTRIBUTION='1'
  Push-Location (Join-Path $root 'editor')
  try{
   & $node node_modules/typescript/bin/tsc --noEmit
   if($LASTEXITCODE -ne 0){throw 'Editor types failed'}
   & $node node_modules/vite/bin/vite.js build --mode distribution
   if($LASTEXITCODE -ne 0){throw 'Static Editor build failed'}
   & $node node_modules/vite/bin/vite.js build --config vite.server.config.ts
   if($LASTEXITCODE -ne 0){throw 'Application server build failed'}
  }finally{Pop-Location}
  foreach($dir in @('bin','runtime','web','official','defaults','examples/graphs','notices','tools')){[IO.Directory]::CreateDirectory((Join-Path $stage $dir))|Out-Null}
  Copy-Item -LiteralPath (Join-Path $target 'release/diy-ime2-app.exe') -Destination (Join-Path $stage 'DIY_IME2.exe')
  $desktopRelease = if ($AgentDesktopBundle) { Join-Path $AgentDesktopBundle 'bin' } else { Join-Path $target "$desktopTarget/release" }
  Copy-Item -LiteralPath (Join-Path $desktopRelease 'diy-ime2-desktop-editor.exe') -Destination (Join-Path $stage 'bin/diy-ime2-desktop-editor.exe')
  $desktopLoader = Join-Path $desktopRelease 'WebView2Loader.dll'
  if (Test-Path -LiteralPath $desktopLoader) {
   Copy-Item -LiteralPath $desktopLoader -Destination (Join-Path $stage 'bin/WebView2Loader.dll')
  }
  foreach($name in @('diy-ime2','diy-ime2-wasm-worker','diy-ime2-node-manager','diy-ime2-external-host')){Copy-Item -LiteralPath (Join-Path $target ('release/'+$name+'.exe')) -Destination (Join-Path $stage ('bin/'+$name+'.exe'))}
  if ($IncludeAgentIme) {
   Copy-Item -LiteralPath (Join-Path $target 'release/examples/ime_replay_profile.exe') -Destination (Join-Path $stage 'bin/ime_replay_profile.exe')
   Copy-Item -LiteralPath (Join-Path $target 'release/diy-ime2-tsf-test-profile.exe') -Destination (Join-Path $stage 'diy-ime2-tsf-test-profile.exe')
  }
  if ($IncludeStageCImeTest -or $IncludeAgentIme) {
   Copy-Item -LiteralPath (Join-Path $target 'release/diy_ime2_tsf.dll') -Destination (Join-Path $stage 'bin/diy_ime2_tsf_stage_c.dll')
  }
  if ($IncludeDeveloperTsf) {
   Copy-Item -LiteralPath (Join-Path $target 'release/diy_ime2_tsf.dll') -Destination (Join-Path $stage 'bin/diy_ime2_tsf_developer.dll')
   Copy-Item -LiteralPath (Join-Path $target 'release/diy-ime2-tsf-test-profile.exe') -Destination (Join-Path $stage 'bin/diy-ime2-tsf-registration.exe')
  }
  Copy-Item -LiteralPath $node -Destination (Join-Path $stage 'runtime/node.exe')
  Copy-Item -LiteralPath $dll -Destination (Join-Path $stage 'runtime/wasmtime.dll')
  Copy-Item -LiteralPath (Join-Path $NodeRuntimeRoot 'LICENSE') -Destination (Join-Path $stage 'notices/Node-LICENSE.txt')
  Copy-Item -LiteralPath (Join-Path $WasmtimeRoot 'LICENSE') -Destination (Join-Path $stage 'notices/Wasmtime-LICENSE.txt')
  if($llama){
   # Local inference (#310): the isolated worker loads only these pinned DLLs from llama/.
   Copy-Item -LiteralPath (Join-Path $target 'release/diy-ime2-inference-worker.exe') -Destination (Join-Path $stage 'bin/diy-ime2-inference-worker.exe')
   [IO.Directory]::CreateDirectory((Join-Path $stage 'llama'))|Out-Null
   foreach($name in $llama.dlls.Keys){Copy-Item -LiteralPath $llama.dlls[$name] -Destination (Join-Path $stage ('llama/'+$name))}
   Copy-Item -LiteralPath (Join-Path $root 'distribution/third-party/llama.cpp-LICENSE.txt') -Destination (Join-Path $stage 'notices/llama.cpp-LICENSE.txt')
   Copy-Item -LiteralPath (Join-Path $LlamaRuntimeRoot 'LICENSE-LLVM-OpenMP') -Destination (Join-Path $stage 'notices/LLVM-OpenMP-LICENSE.txt')
  }
  Copy-Item -LiteralPath (Join-Path $root 'editor/dist-server/server.mjs') -Destination (Join-Path $stage 'runtime/server.mjs')
  foreach($entry in Get-ChildItem -LiteralPath (Join-Path $root 'editor/dist') -Force){Copy-Item -LiteralPath $entry.FullName -Destination (Join-Path $stage 'web') -Recurse}
  foreach($entry in Get-ChildItem -LiteralPath (Join-Path $root 'distribution/official') -Force){Copy-Item -LiteralPath $entry.FullName -Destination (Join-Path $stage 'official') -Recurse}
  Copy-Item -LiteralPath (Join-Path $root 'distribution/defaults/dictionary.tsv') -Destination (Join-Path $stage 'defaults/dictionary.tsv')
  Copy-Item -LiteralPath (Join-Path $root 'scripts/probe-skk-index.py') -Destination (Join-Path $stage 'tools/import-skk-dictionary.py')
  Copy-Item -LiteralPath (Join-Path $root 'docs/skk-jisyo-l.md') -Destination (Join-Path $stage 'tools/SKK-JISYO-L.md')
  foreach($entry in Get-ChildItem -LiteralPath (Join-Path $root 'examples/graphs') -File -Filter '*.json'){Copy-Item -LiteralPath $entry.FullName -Destination (Join-Path $stage 'examples/graphs')}
  Copy-Item -LiteralPath (Join-Path $root 'distribution/README-windows.txt') -Destination (Join-Path $stage 'README.txt')
  if ($IncludeAgentIme) {
   $readme = Join-Path $stage 'README.txt'
   (Get-Content -LiteralPath $readme -Raw).Replace('LocalAppData内DIY_IME2','LocalAppData内DIY_IME_Agent') |
    Set-Content -LiteralPath $readme -Encoding utf8
  }
  # Preserve original license/notice files of the bundled browser dependencies.
  $lock=Get-Content (Join-Path $root 'editor/package-lock.json') -Raw | ConvertFrom-Json -AsHashtable
  foreach($record in $lock.packages.GetEnumerator()){
   if(-not $record.Key.StartsWith('node_modules/') -or $record.Value.dev){continue}
   $name=$record.Key.Substring(13)
   $source=Join-Path (Join-Path $root 'editor/node_modules') $name
   if(-not(Test-Path -LiteralPath $source -PathType Container)){continue}
   $destination=Join-Path $stage ('notices/editor/'+$name)
   [IO.Directory]::CreateDirectory($destination)|Out-Null
   foreach($entry in Get-ChildItem -LiteralPath $source -File | Where-Object {$_.Name -match '^(LICENSE|LICENCE|COPYING|NOTICE)'}){Copy-Item -LiteralPath $entry.FullName -Destination (Join-Path $destination $entry.Name)}
  }
  # Native dependencies use the exact locked source already present for this build.
  $pattern='(?m)^name = "([^"]+)"\r?\nversion = "([^"]+)"'
  $cargoSourceHome=if($env:CARGO_HOME){$env:CARGO_HOME}else{Join-Path ([Environment]::GetFolderPath('UserProfile')) '.cargo'}
  $registryRoots=@(Get-ChildItem -LiteralPath (Join-Path $cargoSourceHome 'registry/src') -Directory)
  foreach($match in [regex]::Matches([IO.File]::ReadAllText((Join-Path $root 'Cargo.lock')),$pattern)){
   $name=$match.Groups[1].Value+'-'+$match.Groups[2].Value
   foreach($registry in $registryRoots){$source=Join-Path $registry.FullName $name;if(-not(Test-Path -LiteralPath $source -PathType Container)){continue};$destination=Join-Path $stage ('notices/native/'+$name);[IO.Directory]::CreateDirectory($destination)|Out-Null;foreach($entry in Get-ChildItem -LiteralPath $source -File | Where-Object {$_.Name -match '^(LICENSE|LICENCE|COPYING|NOTICE)'}){Copy-Item -LiteralPath $entry.FullName -Destination (Join-Path $destination $entry.Name)}}
  }
  $desktopNotices = Join-Path $stage 'notices/desktop'
  if ($AgentDesktopBundle) {
   Copy-Item -LiteralPath (Join-Path $AgentDesktopBundle 'notices/desktop') -Destination $desktopNotices -Recurse
  } else {
  [IO.Directory]::CreateDirectory($desktopNotices) | Out-Null
  Get-ChildItem -LiteralPath (Join-Path $root 'distribution/third-party/desktop') -File |
   Copy-Item -Destination $desktopNotices
  $desktopPackages = @($desktopMetadata.packages | Where-Object { $_.source -like 'registry+*' } | Sort-Object name,version)
  $bindings = @($desktopPackages | Where-Object { $_.name -eq 'webview2-com-sys' })
  if ($bindings.Count -ne 1 -or $bindings[0].version -ne '0.39.1') {
   throw 'Desktop WebView2 SDK notice requires review for the current bindings'
  }
  $sdk = Split-Path -Parent $bindings[0].manifest_path
  $sdkFiles = @{
   'WebView2LoaderStatic.lib' = '89C6B872783B8F6C3CEDBFF618ADB42082D455C615453AE10CFC753F1E8F25D8'
   'WebView2Loader.dll' = '86545B66CDB0603BC26B626FB9AD610CB6E71F28D468F5EA66DF23B03DDA96D5'
  }
  foreach ($file in $sdkFiles.Keys) {
   if ((Get-FileHash -LiteralPath (Join-Path $sdk "x64/$file")).Hash -ne $sdkFiles[$file]) {
    throw "WebView2 SDK file differs from Microsoft.Web.WebView2 1.0.3800.47: $file"
   }
  }
  if ((Test-Path -LiteralPath $desktopLoader) -and (Get-FileHash -LiteralPath $desktopLoader).Hash -ne $sdkFiles['WebView2Loader.dll']) {
   throw 'Shipped WebView2 Loader DLL differs from the pinned SDK'
  }
  foreach ($package in $desktopPackages) {
   $source = Split-Path -Parent $package.manifest_path
   $name = "$($package.name)-$($package.version)"
   $destination = Join-Path $desktopNotices $name
   [IO.Directory]::CreateDirectory($destination) | Out-Null
   Get-ChildItem -LiteralPath $source -File | Where-Object { $_.Name -match '^(LICENSE|LICENCE|COPYING|NOTICE)' } |
    Copy-Item -Destination $destination
   if ($package.license -match '\bMPL-2\.0\b') {
    if ($package.name -eq 'cssparser') {
     Copy-Item -LiteralPath (Join-Path $source 'LICENSE') -Destination (Join-Path $desktopNotices 'MPL-2.0.txt')
    }
    $sourceArchive = Join-Path $destination ($name + '-source.zip')
    Compress-Archive -LiteralPath $source -DestinationPath $sourceArchive -CompressionLevel Optimal
   }
  }
  $desktopPackages | Select-Object name,version,license,license_file,repository |
   ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $desktopNotices 'dependencies.json') -Encoding utf8
  }
  $files=@(Get-ChildItem -LiteralPath $stage -File -Recurse | Sort-Object FullName | ForEach-Object { @{path=$_.FullName.Substring($stage.Length+1).Replace('\','/');bytes=$_.Length;sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()} })
  $pin=Get-Content (Join-Path $root 'distribution/official/pin.json') -Raw | ConvertFrom-Json
  $receipt=@{formatVersion=1;sourceRepository='pitapa79/DIY_IME';sourceCommit=$(if($SourceCommit){$SourceCommit}else{$null});sourceKind=$(if($SourceCommit){'pinned-pipeline'}else{'development-worktree'});nodeVersion='24.22.1';wasmtimeVersion='50.0.1';desktopWebview='webview2-evergreen';llamaCppRelease=$(if($llama){$llama.release}else{$null});official=$pin;files=$files}
  if ($AgentDesktopBundle) {
   $receipt.desktopSourceCommit=$desktopSource
   $receipt.desktopManifestSha256=$DesktopManifestSha256
  }
  $receipt | ConvertTo-Json -Depth 10 | Set-Content (Join-Path $stage 'bundle-manifest.json') -Encoding utf8
  [IO.Directory]::Move($stage,$out)
  Compress-Archive -LiteralPath $out -DestinationPath $archive -CompressionLevel Optimal
  Write-Output ('Windows application: '+$out)
  Write-Output ('Archive SHA256: '+(Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant())
 }finally{Pop-Location}
}finally{
 foreach($v in $vars){[Environment]::SetEnvironmentVariable($v,$saved[$v],'Process')}
 # Keep a uniquely owned failed stage for inspection, without recursive cleanup of caller paths.
}
