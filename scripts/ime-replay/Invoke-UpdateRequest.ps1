# Runs inside the elevated scheduled task registered by Register-UpdateTask.ps1.
# Takes one request written by Request-Update.ps1 and updates the registered
# replay build it names. Install.ps1 verifies the manifest and every file.
$ErrorActionPreference = 'Stop'
# Outside AppData: packaged apps (MSIX) see a redirected AppData, so a request
# written there from such an app would not reach the task.
$inbox = Join-Path ([Environment]::GetFolderPath('UserProfile')) '.diy-ime-replay'
$requestFile = Join-Path $inbox 'request.json'
$resultFile = Join-Path $inbox 'result.json'
$id = $null
try {
    $request = Get-Content -LiteralPath $requestFile -Raw | ConvertFrom-Json
    [IO.File]::Delete($requestFile)
    $id = $request.id
    $outcome = & (Join-Path $PSScriptRoot 'Install.ps1') -Manifest $request.manifest -ManifestSha256 $request.sha256 -Install -UpdateOnly 3>$null
    $reply = @{ id = $id; ok = $true; result = $outcome }
} catch {
    $reply = @{ id = $id; ok = $false; error = $_.Exception.Message }
}
$temporary = "$resultFile.new"
[IO.File]::WriteAllText($temporary, ($reply | ConvertTo-Json -Depth 5))
[IO.File]::Move($temporary, $resultFile, $true)
