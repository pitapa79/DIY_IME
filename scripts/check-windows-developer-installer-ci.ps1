param([Parameter(Mandatory)][string]$Installer)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    $env:RUNNER_OS -ne 'Windows' -or !$env:RUNNER_TEMP -or ![Environment]::Is64BitProcess) {
    throw 'Run this machine-registration check only on the disposable x64 GitHub Actions runner.'
}

$installerPath = (Resolve-Path -LiteralPath $Installer).Path
$receipt = Get-Content -Raw -LiteralPath ([IO.Path]::ChangeExtension($installerPath, '.json')) | ConvertFrom-Json
$productCode = [guid]::Parse($receipt.productCode).ToString('B')
if ((Get-FileHash -LiteralPath $installerPath -Algorithm SHA256).Hash -ne $receipt.installerSha256) {
    throw 'The MSI differs from its build receipt.'
}
$program = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DIY IME Developer'
$shortcut = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) 'DIY IME Developer Editor.lnk'
$class = '{B155BD94-E6CD-4E4B-8FFB-0D6CDE83ABA3}'
$classKey = "HKLM:\Software\Classes\CLSID\$class"
$tipKey = "HKLM:\Software\Microsoft\CTF\TIP\$class"
$productKey = "HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$productCode"
$msiexec = Join-Path ([Environment]::SystemDirectory) 'msiexec.exe'
$logRoot = Join-Path $env:RUNNER_TEMP 'diy-ime-installer-lifecycle'

function Assert-Clean {
    foreach ($path in @($program, $shortcut, $classKey, $tipKey, $productKey)) {
        if (Test-Path -LiteralPath $path) { throw "Unexpected remaining installer state: $path" }
    }
}

function Invoke-Installer([string]$Verb, [string]$Target, [string]$LogName, [int[]]$AllowedExitCodes) {
    $log = Join-Path $logRoot $LogName
    $arguments = @($Verb, ('"{0}"' -f $Target), '/qn', '/norestart', '/l*v', ('"{0}"' -f $log))
    $process = Start-Process -FilePath $msiexec -ArgumentList $arguments -WindowStyle Hidden -PassThru -Wait
    if ($process.ExitCode -notin $AllowedExitCodes) {
        if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log -Tail 60 | Write-Host }
        throw "Windows Installer returned $($process.ExitCode) for $Verb."
    }
}

Assert-Clean
New-Item -Path $logRoot -ItemType Directory -Force | Out-Null
try {
    Invoke-Installer '/i' $installerPath 'install.log' @(0)
    foreach ($path in @($shortcut, $classKey, $tipKey, $productKey)) {
        if (!(Test-Path -LiteralPath $path)) { throw "Installer did not create $path." }
    }
    $expectedDll = Join-Path $program 'bin\diy_ime2_tsf_developer.dll'
    $server = Get-Item -LiteralPath (Join-Path $classKey 'InprocServer32')
    if ($server.GetValue('') -ine $expectedDll -or $server.GetValue('ThreadingModel') -ne 'Apartment') {
        throw 'The COM registration does not reference the installed development TIP DLL.'
    }
    $shell = New-Object -ComObject WScript.Shell
    if ($shell.CreateShortcut($shortcut).TargetPath -ine (Join-Path $program 'DIY_IME2.exe')) {
        throw 'The Start menu shortcut does not reference the installed Editor.'
    }
    $status = & (Join-Path $program 'bin\diy-ime2-tsf-registration.exe') status
    if ($LASTEXITCODE -ne 0 -or ($status -join ' ') -notmatch 'registered=true') {
        throw "Windows TSF did not report the developer profile: $status"
    }
    $manifestHash = (Get-FileHash -LiteralPath (Join-Path $program 'bundle-manifest.json')).Hash
    if ($manifestHash -ne $receipt.payloadManifestSha256) { throw 'Installed payload manifest differs.' }
    $env:DIY_IME_INSTALLED_DISTRIBUTION = $program
    $env:DIY_IME_INSTALLED_COMMIT = $receipt.sourceCommit
    try {
        Push-Location -LiteralPath (Join-Path $PSScriptRoot '..')
        try {
            node --input-type=module -e "import { verifyWindowsDistribution } from './scripts/verify-windows-distribution.mjs'; const m = verifyWindowsDistribution(process.env.DIY_IME_INSTALLED_DISTRIBUTION, {sourceCommit: process.env.DIY_IME_INSTALLED_COMMIT}); console.log('Installed payload verified: ' + m.files.length + ' files');"
            if ($LASTEXITCODE -ne 0) { throw 'Installed payload verification failed.' }
        } finally { Pop-Location }
    } finally {
        Remove-Item Env:DIY_IME_INSTALLED_DISTRIBUTION, Env:DIY_IME_INSTALLED_COMMIT
    }
} finally {
    Invoke-Installer '/x' $productCode 'uninstall.log' @(0, 1605)
    Assert-Clean
}
Write-Output 'Verified MSI install, registered developer TIP and uninstall on the hosted Windows runner.'
