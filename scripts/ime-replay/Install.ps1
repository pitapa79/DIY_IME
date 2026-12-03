[CmdletBinding(DefaultParameterSetName = 'Check')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Check')]
    [Parameter(Mandatory, ParameterSetName = 'Install')]
    [string]$Manifest,
    [Parameter(Mandatory, ParameterSetName = 'Check')]
    [Parameter(Mandatory, ParameterSetName = 'Install')]
    [ValidatePattern('^[0-9A-Fa-f]{64}$')]
    [string]$ManifestSha256,
    [Parameter(Mandatory, ParameterSetName = 'Install')]
    [switch]$Install,
    [Parameter(Mandatory, ParameterSetName = 'Remove')]
    [switch]$Remove
)

# Each build is staged in its own version directory under $root, and the COM
# registration names the current one. An update stages the new version and
# repoints the registration: processes that already loaded the old DLL keep it
# (and its Host beside it) until they exit, so no sign-out is needed. Version
# directories that are still in use stay behind and are removed by a later
# -Install or -Remove.
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or ![Environment]::Is64BitProcess) { throw 'Use x64 PowerShell on Windows.' }
$service = '{EECF857D-82EB-4C57-9592-257F6ECF62F1}'
$root = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DIY-IME-Local-Replay'
$ownerFile = Join-Path $root 'installation.json'
$classKey = "HKLM:\Software\Classes\CLSID\$service"
$serverKey = Join-Path $classKey 'InprocServer32'
$tipKey = "HKLM:\Software\Microsoft\CTF\TIP\$service"
$userClassKey = "HKCU:\Software\Classes\CLSID\$service"
$names = @('diy_ime2_tsf.dll', 'diy-ime2-tsf-test-profile.exe',
    'diy-ime2-external-host.exe', 'ime_replay_profile.exe', 'ime-execution.json')
# Optional: the compiled official module the Host uses only from this
# administrator-only directory (official-compiled.bin next to the config).
$optionalNames = @('official-compiled.bin')

if ($Install -or $Remove) {
    $principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'This operation requires a pre-authorized elevated PowerShell. This script does not request elevation.'
    }
}

function Test-PlainDirectory([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force
    $item.PSIsContainer -and !($item.Attributes -band [IO.FileAttributes]::ReparsePoint)
}

function Read-BuildManifest([string]$Path) {
    $bytes = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $Path).Path)
    $digest = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes))
    if ($digest -ne $ManifestSha256) { throw 'The manifest does not match the approved SHA-256.' }
    $build = [Text.Encoding]::UTF8.GetString($bytes) | ConvertFrom-Json -AsHashtable
    $present = @($names) + @($optionalNames | Where-Object { $build.files.ContainsKey($_) })
    if ($build.commit -notmatch '^[a-f0-9]{40}$' -or $build.files.Count -ne $present.Count) {
        throw 'The build manifest must name a Git commit, the five files and only known optional files.'
    }
    $build.present = $present
    foreach ($name in $present) {
        $file = $build.files[$name]
        if (!$file -or $file.sha256 -notmatch '^[a-f0-9]{64}$' -or
            ![IO.Path]::IsPathFullyQualified($file.path)) { throw "Incomplete manifest entry: $name." }
        $item = Get-Item -LiteralPath $file.path -Force
        if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            (Get-FileHash -LiteralPath $item.FullName).Hash -ne $file.sha256) {
            throw "Manifest verification failed: $name."
        }
    }
    $build.version = '{0}-{1}' -f $build.commit.Substring(0, 12), $digest.Substring(0, 8).ToLowerInvariant()
    $build
}

# The record lives in the administrator-only installation directory and lists
# every version directory with the hashes of its files.
function Read-Installation {
    if (!(Test-Path -LiteralPath $root)) { return $null }
    if (!(Test-PlainDirectory $root)) { throw 'The installation directory is not a plain directory.' }
    if (!(Test-Path -LiteralPath $ownerFile)) {
        throw 'The installation directory has no record. Remove it with the installer that created it.'
    }
    $record = Get-Content -LiteralPath $ownerFile -Raw | ConvertFrom-Json -AsHashtable
    if ($record.service -ne $service -or $record.versions -isnot [hashtable]) {
        throw 'The installation record is invalid.'
    }
    $expected = @($record.versions.Keys) + 'installation.json'
    foreach ($entry in Get-ChildItem -LiteralPath $root -Force) {
        if ($entry.Name -notin $expected) { throw "Unexpected entry in the installation directory: $($entry.Name)." }
    }
    foreach ($version in $record.versions.Keys) {
        if ($version -notmatch '^[a-f0-9]{12}-[a-f0-9]{8}$') { throw "Invalid version name: $version." }
        $directory = Join-Path $root $version
        if (!(Test-Path -LiteralPath $directory)) { continue }
        if (!(Test-PlainDirectory $directory)) { throw "Not a plain directory: $version." }
        foreach ($entry in Get-ChildItem -LiteralPath $directory -Force) {
            $sha = $record.versions[$version].files[$entry.Name]
            if ($entry.PSIsContainer -or !$sha -or (Get-FileHash -LiteralPath $entry.FullName).Hash -ne $sha) {
                throw "The installed file does not match the record: $version\$($entry.Name)."
            }
        }
    }
    if ($record.current -and !$record.versions.ContainsKey($record.current)) { throw 'The current version is not recorded.' }
    $record
}

function Write-Installation($Record) {
    $temporary = "$ownerFile.new"
    [IO.File]::WriteAllText($temporary, ($Record | ConvertTo-Json -Depth 5))
    [IO.File]::Move($temporary, $ownerFile, $true)
}

function Get-RegisteredDll {
    if (!(Test-Path -LiteralPath $serverKey)) { return $null }
    (Get-Item -LiteralPath $serverKey).GetValue('')
}

# Removes version directories other than $Keep; files a process still has
# loaded cannot be deleted and are left for a later run.
function Remove-OldVersions($Record, [string]$Keep) {
    foreach ($version in @($Record.versions.Keys)) {
        if ($version -eq $Keep) { continue }
        $directory = Join-Path $root $version
        try {
            if (Test-Path -LiteralPath $directory) {
                foreach ($name in @($names) + @($optionalNames)) {
                    $file = Join-Path $directory $name
                    if (Test-Path -LiteralPath $file) { [IO.File]::Delete($file) }
                }
                [IO.Directory]::Delete($directory)
            }
            $Record.versions.Remove($version)
        } catch {
            Write-Warning "Version $version is still in use and was kept: $($_.Exception.Message)"
        }
    }
}

function Invoke-ProfileTool([string]$Tool, [string]$Action) {
    & $Tool $Action
    if ($LASTEXITCODE -ne 0) { throw "TSF profile operation failed: $Action ($LASTEXITCODE)." }
}

# TSF leaves empty keys under the TIP key after the profile and categories are
# unregistered. The key counts as gone when nothing below it holds a value.
function Remove-EmptyTipKey {
    if (!(Test-Path -LiteralPath $tipKey)) { return }
    $keys = @(Get-Item -LiteralPath $tipKey) + @(Get-ChildItem -LiteralPath $tipKey -Recurse)
    if (@($keys | Where-Object { $_.ValueCount -gt 0 }).Count) {
        throw 'The TSF profile registry key still holds values.'
    }
    Remove-Item -LiteralPath $tipKey -Recurse
}

function Assert-Ownership($Record) {
    $dll = Get-RegisteredDll
    if ($dll) {
        if (!$Record -or !$Record.current -or $dll -ne (Join-Path $root "$($Record.current)\diy_ime2_tsf.dll")) {
            throw 'The COM registration points to a DLL this installation does not own.'
        }
    } elseif ((Test-Path -LiteralPath $classKey) -or (Test-Path -LiteralPath $userClassKey)) {
        throw 'A COM registration exists that this installation does not own.'
    } elseif ((Test-Path -LiteralPath $tipKey) -and !$Record) {
        throw 'A TSF profile key exists that this installation does not own.'
    }
}

$lock = [Threading.Mutex]::new($false, "Global\DIY-IME-Stage-A-$service")
$locked = $false
try {
    try { $locked = $lock.WaitOne(0) } catch [Threading.AbandonedMutexException] { $locked = $true }
    if (!$locked) { throw 'Another TSF registration is active.' }
    $record = Read-Installation
    Assert-Ownership $record

    if ($Remove) {
        if (!$record) { throw 'There is no replay installation to remove.' }
        if (Get-RegisteredDll) {
            Invoke-ProfileTool (Join-Path $root "$($record.current)\diy-ime2-tsf-test-profile.exe") remove
            Remove-EmptyTipKey
            Remove-Item -LiteralPath $serverKey
            Remove-Item -LiteralPath $classKey
        } else {
            Remove-EmptyTipKey
        }
        $record.current = $null
        Remove-OldVersions $record $null
        if ($record.versions.Count) {
            Write-Installation $record
            [pscustomobject]@{ operation = 'removed'; keptInUse = @($record.versions.Keys) }
        } else {
            [IO.File]::Delete($ownerFile)
            [IO.Directory]::Delete($root)
            [pscustomobject]@{ operation = 'removed'; keptInUse = @() }
        }
        return
    }

    $build = Read-BuildManifest $Manifest
    $registered = [bool](Get-RegisteredDll)
    if (!$Install) {
        [pscustomobject]@{
            operation = if ($registered) { 'update' } else { 'install' }
            from = if ($record) { $record.current } else { $null }
            commit = $build.commit; version = $build.version; destination = $root; uacNeeded = $true
        }
        return
    }
    if ($record -and $record.current -eq $build.version) { throw 'This build is already the current version.' }

    if (!$record) {
        New-Item -ItemType Directory -Path $root | Out-Null
        $record = @{ service = $service; current = $null; versions = @{} }
    }
    $directory = Join-Path $root $build.version
    if (Test-Path -LiteralPath $directory) { throw "The version directory already exists: $($build.version)." }
    New-Item -ItemType Directory -Path $directory | Out-Null
    $hashes = @{}
    foreach ($name in $build.present) { $hashes[$name] = $build.files[$name].sha256 }
    $record.versions[$build.version] = @{ commit = $build.commit; files = $hashes }
    Write-Installation $record
    try {
        foreach ($name in $build.present) {
            $destination = Join-Path $directory $name
            [IO.File]::Copy($build.files[$name].path, $destination)
            if ((Get-FileHash -LiteralPath $destination).Hash -ne $build.files[$name].sha256) {
                throw "Staged file verification failed: $name."
            }
        }
    } catch {
        $original = $_
        Remove-OldVersions $record $record.current
        if ($record.versions.Count) { Write-Installation $record } else {
            [IO.File]::Delete($ownerFile)
            [IO.Directory]::Delete($root)
        }
        throw $original
    }
    $dllFile = Join-Path $directory 'diy_ime2_tsf.dll'
    $previous = $record.current
    if ($registered) {
        # The TSF profile names only the CLSID, so repointing the server is the update.
        Set-Item -LiteralPath $serverKey -Value $dllFile
        $record.current = $build.version
        Write-Installation $record
    } else {
        Remove-EmptyTipKey
        New-Item -Path $classKey | Out-Null
        New-Item -Path $serverKey | Out-Null
        Set-Item -LiteralPath $serverKey -Value $dllFile
        New-ItemProperty -LiteralPath $serverKey -Name 'ThreadingModel' -PropertyType String -Value 'Apartment' | Out-Null
        try {
            Invoke-ProfileTool (Join-Path $directory 'diy-ime2-tsf-test-profile.exe') register
        } catch {
            $original = $_
            try { Invoke-ProfileTool (Join-Path $directory 'diy-ime2-tsf-test-profile.exe') remove } catch { Write-Warning $_.Exception.Message }
            Remove-EmptyTipKey
            Remove-Item -LiteralPath $serverKey
            Remove-Item -LiteralPath $classKey
            throw $original
        }
        $record.current = $build.version
        Write-Installation $record
    }
    Remove-OldVersions $record $build.version
    Write-Installation $record
    [pscustomobject]@{
        operation = if ($registered) { 'updated' } else { 'registered' }
        from = $previous; commit = $build.commit; version = $build.version
        keptInUse = @($record.versions.Keys | Where-Object { $_ -ne $build.version })
        verifyFromNormalUser = $true
    }
} finally {
    if ($locked) { $lock.ReleaseMutex() }
    $lock.Dispose()
}
