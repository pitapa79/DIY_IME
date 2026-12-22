[CmdletBinding()]
param(
    [Parameter(Mandatory, Position=0)]
    [ValidateSet('install','update','rollback','status','verify','editor','uninstall','enable-updates','disable-updates','reset','restore')]
    [string]$Action,
    [string]$Bundle,
    [ValidatePattern('^[a-f0-9]{32}$')][string]$Snapshot,
    [switch]$AcceptUnattendedUpdates
)
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or ![Environment]::Is64BitProcess) { throw 'Use Windows x64 PowerShell 7.' }
$admin = ([Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
$maintenance = $Action -in 'install','uninstall','enable-updates','disable-updates'
if ($maintenance -ne $admin) {
    if ($maintenance) { throw 'Run this maintenance action from an approved administrator PowerShell.' }
    throw 'Use a normal PowerShell for daily Agent operations.'
}
$installer = Join-Path $PSScriptRoot 'ime-replay/Install.ps1'
$task = Join-Path $PSScriptRoot 'ime-replay/Register-UpdateTask.ps1'
if ($Action -eq 'verify') {
    if (!$Bundle) { throw 'Specify -Bundle pointing to the unpacked Agent build.' }
    $manifest = (Resolve-Path -LiteralPath (Join-Path $Bundle 'bundle-manifest.json')).Path
    return (& $installer -VerifyBundle -Manifest $manifest -ManifestSha256 (Get-FileHash -LiteralPath $manifest).Hash) | ConvertTo-Json
}
$state = & $installer -Status
if ($Action -eq 'status') {
    try {
        $taskState = [string](Get-ScheduledTask -TaskName 'DIY-IME Replay Update' -ErrorAction Stop).State
    } catch {
        $taskState = if ($_.CategoryInfo.Category -eq 'ObjectNotFound') { 'Missing' } else { 'Unknown' }
    }
    $state | Add-Member -NotePropertyName updateTask -NotePropertyValue $taskState
    return $state | ConvertTo-Json -Compress
}
if ($state.registered -and !$state.agent) { throw 'Legacy Replay is registered. Explicitly remove it before installing Agent.' }
if ($Action -ne 'install' -and !$state.registered) { throw 'Agent is not installed.' }
if ($Action -in 'install','enable-updates' -and !$AcceptUnattendedUpdates) {
    throw 'The PC owner must explicitly accept the elevated test DLL update task with -AcceptUnattendedUpdates.'
}
switch ($Action) {
    'rollback' {
        if (!$state.previous) { throw 'No previous Agent build is available.' }
        $Bundle = Join-Path $state.root $state.previous
    }
    'editor' {
        $exe = Join-Path $state.root "$($state.version)\DIY_IME2.exe"
        Start-Process -FilePath $exe -WorkingDirectory (Split-Path -LiteralPath $exe)
        return
    }
    'uninstall' {
        & $task -Unregister | Out-Null
        return (& $installer -Remove -AgentOnly) | ConvertTo-Json
    }
    'enable-updates' { return (& $task) | ConvertTo-Json }
    'disable-updates' { return (& $task -Unregister) | ConvertTo-Json }
    { $_ -in 'reset','restore' } {
        $data = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'DIY_IME_Agent'
        $source = $null
        if ($Action -eq 'restore') {
            if (!$Snapshot -or !(Test-Path -LiteralPath "$data.$Snapshot" -PathType Container)) { throw 'Missing snapshot.' }
            $source = "$data.$Snapshot"
        }
        $id = [guid]::NewGuid().ToString('N')
        $saved = $null
        if (Test-Path -LiteralPath $data) {
            try { [IO.Directory]::Move($data, "$data.$id") } catch {
                # An app that has the Agent IME selected keeps its Host, and the
                # Host keeps the data open. Name the apps instead of "Access denied".
                $processes = @(Get-CimInstance Win32_Process)
                $apps = foreach ($process in $processes | Where-Object { $_.ExecutablePath -and
                    $_.ExecutablePath.StartsWith("$($state.root)\", [StringComparison]::OrdinalIgnoreCase) }) {
                    $parent = $processes | Where-Object ProcessId -eq $process.ParentProcessId | Select-Object -First 1
                    if ($process.Name -eq 'diy-ime2-external-host.exe' -and $parent) { $parent.Name } else { $process.Name }
                }
                $using = if ($apps) { " In use by: $(($apps | Sort-Object -Unique) -join ', ')." }
                throw "Agent data is unchanged because it could not be moved.$using Close the Agent editor, switch those apps to another input method and retry. $($_.Exception.Message)"
            }
            $saved = $id
        }
        try {
            if ($source) { [IO.Directory]::Move($source, $data) }
        } catch {
            if ($saved) { [IO.Directory]::Move("$data.$id", $data) }
            throw
        }
        return @{ operation=$Action; previousSnapshot=$saved } | ConvertTo-Json
    }
}
if (!$Bundle) { throw 'Specify -Bundle pointing to the unpacked Agent build.' }
$manifest = (Resolve-Path -LiteralPath (Join-Path $Bundle 'bundle-manifest.json')).Path
$hash = (Get-FileHash -LiteralPath $manifest).Hash
$metadata = Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json
if ($metadata.files.path -notcontains 'bin/diy_ime2_tsf_stage_c.dll') { throw 'Expected an Agent build.' }
$params = @{ Manifest=$manifest; ManifestSha256=$hash }
$plan = & $installer @params -AgentOnly
if ($Action -eq 'install') {
    if ($plan.operation -ne 'install') { throw 'Already installed. Use update or enable-updates.' }
    $outcome = & $installer @params -Install -AgentOnly
    & $task | Out-Null
} else {
    if ($plan.operation -ne 'update') { throw 'Agent is not registered.' }
    if ($plan.from -eq $plan.version) { return $state | ConvertTo-Json }
    $outcome = & (Join-Path $PSScriptRoot 'ime-replay/Request-Update.ps1') @params
}
$after = & $installer -Status
if (!$after.registered -or !$after.agent -or $after.version -ne $plan.version) { throw 'Agent verification failed.' }
$outcome | ConvertTo-Json -Depth 5
