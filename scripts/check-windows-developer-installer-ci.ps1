param(
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$PriorInstaller,
    [Parameter(Mandatory)][string]$RollbackFixture
)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    $env:RUNNER_OS -ne 'Windows' -or !$env:RUNNER_TEMP -or ![Environment]::Is64BitProcess) {
    throw 'Run this machine-registration check only on the disposable x64 GitHub Actions runner.'
}

function Read-Package([string]$Msi) {
    $path = (Resolve-Path -LiteralPath $Msi).Path
    $receipt = Get-Content -Raw -LiteralPath ([IO.Path]::ChangeExtension($path, '.json')) | ConvertFrom-Json
    if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $receipt.installerSha256) {
        throw 'The MSI differs from its build receipt.'
    }
    $productCode = [guid]::Parse($receipt.productCode).ToString('B')
    return [pscustomobject]@{
        Path = $path
        ProductCode = $productCode
        RegistryKey = "HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$productCode"
        Receipt = $receipt
    }
}

$current = Read-Package $Installer
$prior = Read-Package $PriorInstaller
$rollback = Read-Package $RollbackFixture
if ([version]$prior.Receipt.version -ge [version]$current.Receipt.version -or
    $prior.ProductCode -eq $current.ProductCode -or
    $prior.Receipt.payloadManifestSha256 -ne $current.Receipt.payloadManifestSha256) {
    throw 'The upgrade fixture must have an older version, a distinct product code and the same payload.'
}
if ($current.Receipt.distribution -ne 'developer-windows-x64' -or
    $prior.Receipt.distribution -ne 'developer-windows-x64' -or
    $rollback.Receipt.distribution -ne 'developer-windows-x64-rollback-fixture' -or
    $rollback.Receipt.version -ne $current.Receipt.version -or
    $rollback.Receipt.payloadManifestSha256 -ne $current.Receipt.payloadManifestSha256 -or
    $rollback.ProductCode -in @($current.ProductCode, $prior.ProductCode)) {
    throw 'The rollback MSI must be a distinct test package for the upgrade version and payload.'
}
$program = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DIY IME Developer'
$shortcut = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) 'DIY IME Developer Editor.lnk'
$class = '{B155BD94-E6CD-4E4B-8FFB-0D6CDE83ABA3}'
$profile = '{F83DE279-5C9C-414B-9919-FDA8A1D4E636}'
$classKey = "HKLM:\Software\Classes\CLSID\$class"
$tipKey = "HKLM:\Software\Microsoft\CTF\TIP\$class"
$profileKey = "$tipKey\LanguageProfile\0x00000411\$profile"
$msiexec = Join-Path ([Environment]::SystemDirectory) 'msiexec.exe'
$versions = Join-Path $program 'versions'

function Get-InstallRoot($Package) {
    return Join-Path $versions $Package.Receipt.version
}

function Assert-OnlyVersion($Package) {
    $names = @(Get-ChildItem -LiteralPath $versions -Directory | ForEach-Object Name)
    if ($names.Count -ne 1 -or $names[0] -ne $Package.Receipt.version) {
        throw "Unexpected version folders: $($names -join ', ')"
    }
}
$logRoot = Join-Path $env:RUNNER_TEMP 'diy-ime-installer-lifecycle'

function Assert-Clean {
    foreach ($path in @($program, $shortcut, $classKey, $tipKey, $current.RegistryKey, $prior.RegistryKey, $rollback.RegistryKey)) {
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

function Assert-Installed($Package) {
    foreach ($path in @($shortcut, $classKey, $profileKey, $Package.RegistryKey)) {
        if (!(Test-Path -LiteralPath $path)) { throw "Installer did not create $path." }
    }
    $root = Get-InstallRoot $Package
    $expectedDll = Join-Path $root 'bin\diy_ime2_tsf_developer.dll'
    $server = Get-Item -LiteralPath (Join-Path $classKey 'InprocServer32')
    if ($server.GetValue('') -ine $expectedDll -or $server.GetValue('ThreadingModel') -ne 'Apartment') {
        throw 'The COM registration does not reference the installed development TIP DLL.'
    }
    $shell = New-Object -ComObject WScript.Shell
    if ($shell.CreateShortcut($shortcut).TargetPath -ine (Join-Path $root 'DIY_IME2.exe')) {
        throw 'The Start menu shortcut does not reference the installed Editor.'
    }
    $status = & (Join-Path $root 'bin\diy-ime2-tsf-registration.exe') status
    if ($LASTEXITCODE -ne 0) {
        throw "Could not query the runner account's TSF state: $status"
    }
    Write-Output "Machine Japanese TSF profile verified. Runner account state: $($status -join ' ')"
    $manifestHash = (Get-FileHash -LiteralPath (Join-Path $root 'bundle-manifest.json')).Hash
    if ($manifestHash -ne $Package.Receipt.payloadManifestSha256) { throw 'Installed payload manifest differs.' }
    $env:DIY_IME_INSTALLED_DISTRIBUTION = $root
    $env:DIY_IME_INSTALLED_COMMIT = $Package.Receipt.sourceCommit
    try {
        Push-Location -LiteralPath (Join-Path $PSScriptRoot '..')
        try {
            node --input-type=module -e "import { verifyWindowsDistribution } from './scripts/verify-windows-distribution.mjs'; const m = verifyWindowsDistribution(process.env.DIY_IME_INSTALLED_DISTRIBUTION, {sourceCommit: process.env.DIY_IME_INSTALLED_COMMIT}); console.log('Installed payload verified: ' + m.files.length + ' files');"
            if ($LASTEXITCODE -ne 0) { throw 'Installed payload verification failed.' }
        } finally { Pop-Location }
    } finally {
        Remove-Item Env:DIY_IME_INSTALLED_DISTRIBUTION, Env:DIY_IME_INSTALLED_COMMIT
    }
}

function Assert-UserData {
    if ((Get-FileHash -LiteralPath $sentinel -Algorithm SHA256).Hash -ne $sentinelHash) {
        throw 'Installer maintenance modified the test account data.'
    }
}

function Start-TipHolder($Package) {
    # A process that has loaded the TIP DLL stands in for an application where
    # the developer IME was used, such as Explorer.
    $dll = Join-Path (Get-InstallRoot $Package) 'bin\diy_ime2_tsf_developer.dll'
    $holderScript = "Add-Type -Name H -Namespace DiyIme -MemberDefinition '[DllImport(""kernel32"", CharSet = CharSet.Unicode, SetLastError = true)] public static extern IntPtr LoadLibraryW(string p);'; if ([DiyIme.H]::LoadLibraryW('$dll') -eq [IntPtr]::Zero) { exit 3 }; Start-Sleep -Seconds 300"
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($holderScript))
    $holder = Start-Process -FilePath ([Diagnostics.Process]::GetCurrentProcess().MainModule.FileName) -ArgumentList @('-NoProfile', '-EncodedCommand', $encoded) -WindowStyle Hidden -PassThru
    $deadline = (Get-Date).AddSeconds(60)
    while ($true) {
        if ($holder.HasExited) { throw "The DLL holder exited with $($holder.ExitCode)." }
        $holder.Refresh()
        if ($holder.Modules | Where-Object { $_.FileName -ieq $dll }) { return $holder }
        if ((Get-Date) -gt $deadline) {
            Stop-Process -Id $holder.Id -Force
            throw 'The DLL holder did not load the developer TIP.'
        }
        Start-Sleep -Milliseconds 200
    }
}

function Stop-TipHolder($Holder) {
    if (!$Holder.HasExited) { Stop-Process -Id $Holder.Id -Force }
    $Holder.WaitForExit()
}

function Assert-InUseRefused($Package) {
    # Explicit maintenance of the same version must stop, keep the
    # installation and explain what to close instead of the generic error 1722.
    $holder = Start-TipHolder $Package
    try {
        $log = 'repair-in-use.log'
        Invoke-Installer '/fa' $Package.ProductCode $log @(1603)
        $messages = Get-Content -LiteralPath (Join-Path $logRoot $log) -Raw
        if ($messages -notmatch 'CheckDeveloperFilesClosed' -or
            $messages -notmatch 'switch to another input method, sign out and sign in again') {
            throw 'Maintenance with the developer TIP in use did not stop with the close-and-sign-out guidance.'
        }
        Write-Output 'Maintenance with the developer TIP loaded was refused with guidance and rolled back.'
    } finally {
        Stop-TipHolder $holder
    }
}

function Assert-UpgradeWhileInUse($From, $To) {
    # A newer version installs beside the loaded one, so an application that
    # still holds the older TIP DLL must not block the upgrade.
    $holder = Start-TipHolder $From
    try {
        Invoke-Installer '/i' $To.Path 'upgrade-in-use.log' @(0, 3010)
        if (Test-Path -LiteralPath $From.RegistryKey) { throw 'The older MSI is still registered after upgrade.' }
        Assert-Installed $To
        if ($holder.HasExited) { throw 'The upgrade ended the application holding the older TIP.' }
        Write-Output 'Upgrade succeeded while an application kept the older developer TIP loaded.'
    } finally {
        Stop-TipHolder $holder
    }
}

Assert-Clean
New-Item -Path $logRoot -ItemType Directory -Force | Out-Null
$data = Join-Path $env:LOCALAPPDATA 'DIY_IME2'
New-Item -Path $data -ItemType Directory -Force | Out-Null
$sentinel = Join-Path $data ('installer-test-' + [guid]::NewGuid().ToString('N') + '.txt')
Set-Content -LiteralPath $sentinel -Value 'Synthetic installer test data only.' -Encoding ascii
$sentinelHash = (Get-FileHash -LiteralPath $sentinel -Algorithm SHA256).Hash
try {
    Invoke-Installer '/i' $prior.Path 'install.log' @(0)
    Assert-Installed $prior
    Assert-UserData
    $rollbackLog = 'rollback.log'
    Invoke-Installer '/i' $rollback.Path $rollbackLog @(1603)
    $messages = Get-Content -LiteralPath (Join-Path $logRoot $rollbackLog) -Raw
    if ($messages -notmatch 'CustomAction DiyImeRollbackProbe returned actual error code 1\b' -or
        (Test-Path -LiteralPath $rollback.RegistryKey)) {
        throw 'The expected deferred action failure did not roll back the upgrade fixture.'
    }
    Assert-Installed $prior
    Assert-UserData
    Assert-UpgradeWhileInUse $prior $current
    Assert-UserData
    # Repair removes the older folder that was left while it was in use.
    Invoke-Installer '/fa' $current.ProductCode 'repair.log' @(0)
    Assert-Installed $current
    Assert-OnlyVersion $current
    Assert-UserData
    Assert-InUseRefused $current
    Assert-Installed $current
    Assert-UserData
} catch {
    Write-Host "Installer trial failed before cleanup: $($_.Exception.Message)"
    throw
} finally {
    try {
        try { Invoke-Installer '/x' $rollback.ProductCode 'uninstall-rollback.log' @(0, 1605) }
        finally {
            try { Invoke-Installer '/x' $current.ProductCode 'uninstall-current.log' @(0, 1605) }
            finally { Invoke-Installer '/x' $prior.ProductCode 'uninstall-prior.log' @(0, 1605) }
        }
        Assert-Clean
        Assert-UserData
    } finally {
        if (Test-Path -LiteralPath $sentinel -PathType Leaf) { Remove-Item -LiteralPath $sentinel }
    }
}
Write-Output 'Verified MSI install, rollback, upgrade while in use, repair, registered developer TIP, data preservation and uninstall on the hosted Windows runner.'
