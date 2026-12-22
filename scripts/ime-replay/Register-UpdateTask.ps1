[CmdletBinding()]
param([switch]$Unregister)

# Optional, per PC. Registers a scheduled task that runs Install.ps1 -Install
# elevated, so later updates need no UAC prompt. Whoever can write a build and
# start the task as this user can then put a DLL into every app that uses the
# test IME, including elevated ones. Use it only on a PC whose owner accepts
# that for development.
#
# The task runs a copy of PowerShell, Install.ps1 and the request runner held in
# an administrator-only directory, not the checkout. Run this script again after
# Install.ps1 changes. Removing the task: -Unregister.
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or ![Environment]::Is64BitProcess) { throw 'Use x64 PowerShell 7 on Windows.' }
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'This operation requires a pre-authorized elevated PowerShell. This script does not request elevation.'
}
$taskName = 'DIY-IME Replay Update'
$updater = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DIY-IME-Local-Replay-Updater'

function Get-UpdaterArchive([string]$Directory) {
    if (!(Test-Path -LiteralPath $Directory)) { return }
    $item = Get-Item -LiteralPath $Directory -Force
    if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'The updater directory is a link.'
    }
    $extra = Get-ChildItem -LiteralPath $Directory -Force | Where-Object {
        $_.Name -notin 'pwsh', 'Install.ps1', 'Invoke-UpdateRequest.ps1' -or
        ($_.Attributes -band [IO.FileAttributes]::ReparsePoint)
    }
    if ($extra) { return "$Directory.saved-$([guid]::NewGuid().ToString('N'))" }
}

$archive = Get-UpdaterArchive $updater
if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
    Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
}
if ($archive) {
    # Preserve local backup scripts under the same administrator-owned parent.
    [IO.Directory]::Move($updater, $archive)
    Write-Warning "Previous updater and extra files preserved at $archive"
} elseif (Test-Path -LiteralPath $updater) {
    Remove-Item -LiteralPath $updater -Recurse -Force
}
if ($Unregister) {
    [pscustomobject]@{ operation = 'unregistered'; task = $taskName }
    return
}

New-Item -ItemType Directory -Path $updater | Out-Null
Copy-Item -LiteralPath $PSHOME -Destination (Join-Path $updater 'pwsh') -Recurse
foreach ($name in 'Install.ps1', 'Invoke-UpdateRequest.ps1') {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $name) -Destination $updater
}
$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$action = New-ScheduledTaskAction -Execute (Join-Path $updater 'pwsh\pwsh.exe') -Argument (
    '-NoProfile -NonInteractive -File "{0}"' -f (Join-Path $updater 'Invoke-UpdateRequest.ps1'))
$taskPrincipal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -ExecutionTimeLimit (New-TimeSpan -Minutes 10) -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName $taskName -Action $action -Principal $taskPrincipal -Settings $settings | Out-Null
[pscustomobject]@{ operation = 'registered'; task = $taskName; user = $user; updater = $updater }
