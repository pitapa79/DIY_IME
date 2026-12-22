[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Manifest,
    [Parameter(Mandatory)][ValidatePattern('^[0-9A-Fa-f]{64}$')][string]$ManifestSha256,
    [ValidateRange(10, 600)][int]$TimeoutSeconds = 300
)

# Normal-rights side of the optional UAC-free update (Register-UpdateTask.ps1).
$ErrorActionPreference = 'Stop'
$taskName = 'DIY-IME Replay Update'
if (!(Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue)) {
    throw 'The update task is not registered on this PC. Use the UAC procedure or Register-UpdateTask.ps1.'
}
# Outside AppData: packaged apps (MSIX) see a redirected AppData, so a request
# written there from such an app would not reach the task.
$inbox = Join-Path ([Environment]::GetFolderPath('UserProfile')) '.diy-ime-replay'
$gate = [Threading.Mutex]::new($false, 'Global\DIY-IME-Replay-Request')
$held = $false
try {
    try { $held = $gate.WaitOne(0) } catch [Threading.AbandonedMutexException] { $held = $true }
    if (!$held) { throw 'Another agent update is pending.' }
    if ((Get-ScheduledTask -TaskName $taskName).State -ne 'Ready') { throw 'Update task is busy or disabled.' }
    New-Item -ItemType Directory -Path $inbox -Force | Out-Null
    $resultFile = Join-Path $inbox 'result.json'
    if (Test-Path -LiteralPath $resultFile) { [IO.File]::Delete($resultFile) }
    $id = [guid]::NewGuid().ToString()
    @{ id = $id; manifest = (Resolve-Path -LiteralPath $Manifest).Path; sha256 = $ManifestSha256 } |
        ConvertTo-Json | Set-Content -LiteralPath (Join-Path $inbox 'request.json') -Encoding utf8
    Start-ScheduledTask -TaskName $taskName
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($clock.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
        if (Test-Path -LiteralPath $resultFile) {
            $reply = Get-Content -LiteralPath $resultFile -Raw | ConvertFrom-Json
            if ($reply.id -eq $id) {
                if (!$reply.ok) { throw "The update task failed: $($reply.error)" }
                return $reply.result
            }
        }
        Start-Sleep -Milliseconds 500
    }
    throw 'The update task did not answer in time. Check the registration state with normal rights.'
} finally {
    if ($held) { $gate.ReleaseMutex() }
    $gate.Dispose()
}
