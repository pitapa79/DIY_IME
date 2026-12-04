[CmdletBinding(DefaultParameterSetName = 'Check')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Check')]
    [Parameter(Mandatory, ParameterSetName = 'Install')]
    [Parameter(Mandatory, ParameterSetName = 'Remove')]
    [string]$Manifest,
    [Parameter(Mandatory)]
    [ValidatePattern('^[0-9A-Fa-f]{64}$')]
    [string]$ManifestSha256,
    [Parameter(Mandatory, ParameterSetName = 'Install')]
    [switch]$Install,
    [Parameter(Mandatory, ParameterSetName = 'Remove')]
    [switch]$Remove
)

$ErrorActionPreference = 'Stop'
if (!$IsWindows -or ![Environment]::Is64BitProcess) { throw 'Use x64 PowerShell on Windows.' }
$service = '{EECF857D-82EB-4C57-9592-257F6ECF62F1}'
$stage = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DIY-IME-Local-Replay'
$ownerFile = Join-Path $stage 'installation.json'
$dllFile = Join-Path $stage 'diy_ime2_tsf.dll'
$toolFile = Join-Path $stage 'diy-ime2-tsf-test-profile.exe'
$classKey = "HKLM:\Software\Classes\CLSID\$service"
$serverKey = Join-Path $classKey 'InprocServer32'
$tipKey = "HKLM:\Software\Microsoft\CTF\TIP\$service"
$userClassKey = "HKCU:\Software\Classes\CLSID\$service"
$names = @('diy_ime2_tsf.dll', 'diy-ime2-tsf-test-profile.exe',
    'diy-ime2-external-host.exe', 'ime_replay_profile.exe', 'ime-execution.json')

if ($Install -or $Remove) {
    $principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'This operation requires a pre-authorized elevated PowerShell. This script does not request elevation.'
    }
}

function Invoke-ProfileTool([string]$Action) {
    & $toolFile $Action
    if ($LASTEXITCODE -ne 0) { throw "TSF profile operation failed: $Action ($LASTEXITCODE)." }
}

function Read-BuildManifest([string]$Path, [bool]$VerifySources) {
    $bytes = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $Path).Path)
    $digest = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes))
    if ($digest -ne $ManifestSha256) { throw 'The manifest does not match the approved SHA-256.' }
    $build = [Text.Encoding]::UTF8.GetString($bytes) | ConvertFrom-Json -AsHashtable
    if ($build.commit -notmatch '^[a-f0-9]{40}$' -or $build.files.Count -ne $names.Count) {
        throw 'The build manifest must name a Git commit and exactly five files.'
    }
    foreach ($name in $names) {
        $file = $build.files[$name]
        if (!$file -or $file.sha256 -notmatch '^[a-f0-9]{64}$' -or
            ![IO.Path]::IsPathFullyQualified($file.path)) { throw "Incomplete manifest entry: $name." }
        if (!$VerifySources) { continue }
        $item = Get-Item -LiteralPath $file.path -Force
        if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            (Get-FileHash -LiteralPath $item.FullName).Hash -ne $file.sha256) {
            throw "Manifest verification failed: $name."
        }
    }
    $build
}

if ($Remove) {
    if (!(Test-Path -LiteralPath $stage) -or
        ((Get-Item -LiteralPath $stage -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'The permanent replay installation directory could not be identified.'
    }
    if (Test-Path -LiteralPath $serverKey) {
        if ((Get-Item -LiteralPath $serverKey).GetValue('') -ne $dllFile) {
            throw 'The COM registration points to another DLL.'
        }
    } elseif ((Test-Path -LiteralPath $classKey) -or (Test-Path -LiteralPath $tipKey)) {
        throw 'The remaining registry entries could not be attributed to this installation.'
    }
    $record = Read-BuildManifest $Manifest $false
    foreach ($name in $names) {
        $staged = Join-Path $stage $name
        if ($record.files[$name].sha256 -notmatch '^[a-f0-9]{64}$' -or
            ((Test-Path -LiteralPath $staged) -and (Get-FileHash -LiteralPath $staged).Hash -ne $record.files[$name].sha256)) {
            throw "The installed file does not match the manifest: $name."
        }
    }
    $extras = @(Get-ChildItem -LiteralPath $stage -Force | Where-Object {
        $_.PSIsContainer -or ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $_.Name -notin ($names + 'installation.json')
    })
    if ($extras.Count) { throw 'The installation directory contains unexpected entries.' }
    if (Test-Path -LiteralPath $serverKey) {
        Invoke-ProfileTool remove
        if (Test-Path -LiteralPath $tipKey) { throw 'The TSF profile registry key still exists.' }
        Remove-Item -LiteralPath $serverKey
        Remove-Item -LiteralPath $classKey
    }
    foreach ($name in $names) { [IO.File]::Delete((Join-Path $stage $name)) }
    [IO.File]::Delete($ownerFile)
    [IO.Directory]::Delete($stage)
    return
}

$build = Read-BuildManifest $Manifest $true
foreach ($path in $classKey, $tipKey, $userClassKey, $stage) {
    if (Test-Path -LiteralPath $path) { throw "Existing registration or staging path: $path." }
}
if (!$Install) {
    [pscustomobject]@{ operation = 'preflight'; commit = $build.commit; destination = $stage; uacNeededToInstall = $true }
    return
}

$lock = [Threading.Mutex]::new($false, "Global\DIY-IME-Stage-A-$service")
$locked = $false
$ownsDirectory = $false
$ownsClass = $false
$registrationAttempted = $false
try {
    try { $locked = $lock.WaitOne(0) } catch [Threading.AbandonedMutexException] { $locked = $true }
    if (!$locked) { throw 'Another TSF registration is active.' }
    foreach ($path in $classKey, $tipKey, $userClassKey, $stage) {
        if (Test-Path -LiteralPath $path) { throw "Existing registration or staging path: $path." }
    }
    New-Item -ItemType Directory -Path $stage | Out-Null
    $ownsDirectory = $true
    foreach ($name in $names) {
        $destination = Join-Path $stage $name
        [IO.File]::Copy($build.files[$name].path, $destination)
        if ((Get-FileHash -LiteralPath $destination).Hash -ne $build.files[$name].sha256) {
            throw "Staged file verification failed: $name."
        }
    }
    New-Item -Path $classKey | Out-Null
    $ownsClass = $true
    New-Item -Path $serverKey | Out-Null
    Set-Item -LiteralPath $serverKey -Value $dllFile
    New-ItemProperty -LiteralPath $serverKey -Name 'ThreadingModel' -PropertyType String -Value 'Apartment' | Out-Null
    $registrationAttempted = $true
    Invoke-ProfileTool register
    [IO.File]::WriteAllText($ownerFile, (@{ service = $service; commit = $build.commit } | ConvertTo-Json))
    [pscustomobject]@{ operation = 'registered'; verifyFromNormalUser = $true; commit = $build.commit; destination = $stage }
} catch {
    $original = $_
    if ($registrationAttempted) {
        try { Invoke-ProfileTool remove } catch { Write-Warning $_.Exception.Message }
    }
    if (Test-Path -LiteralPath $tipKey) {
        throw "TSF registration could not be rolled back. Files were retained at $stage. $original"
    }
    if ($ownsClass) {
        if (Test-Path -LiteralPath $serverKey) { Remove-Item -LiteralPath $serverKey }
        Remove-Item -LiteralPath $classKey
    }
    if ($ownsDirectory) {
        foreach ($name in $names) { [IO.File]::Delete((Join-Path $stage $name)) }
        [IO.File]::Delete($ownerFile)
        [IO.Directory]::Delete($stage)
    }
    throw $original
} finally {
    if ($locked) { $lock.ReleaseMutex() }
    $lock.Dispose()
}
