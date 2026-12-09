param()

$ErrorActionPreference = 'Stop'
if (![Environment]::Is64BitProcess -or $env:PROCESSOR_ARCHITECTURE -ne 'AMD64') {
    throw 'Use native x64 Windows PowerShell.'
}
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Record the installer state from the ordinary test account.'
}

function Get-KeyValue($Hive, [string]$Path, [string]$Name = '') {
    $key = $Hive.OpenSubKey($Path, $false)
    if ($null -eq $key) { return $null }
    try { return $key.GetValue($Name) } finally { $key.Dispose() }
}

function Test-Key($Hive, [string]$Path) {
    $key = $Hive.OpenSubKey($Path, $false)
    if ($null -eq $key) { return $false }
    $key.Dispose()
    return $true
}

$developerClass = '{B155BD94-E6CD-4E4B-8FFB-0D6CDE83ABA3}'
$developerProfile = '{F83DE279-5C9C-414B-9919-FDA8A1D4E636}'
$comPath = "Software\Classes\CLSID\$developerClass\InprocServer32"
$tipPath = "Software\Microsoft\CTF\TIP\$developerClass"
$profilePath = "$tipPath\LanguageProfile\0x00000411\$developerProfile"
$programRoot = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DIY IME Developer'
$versions = Join-Path $programRoot 'versions'
$shortcut = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) 'DIY IME Developer Editor.lnk'
$machine = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', 'Registry64')
$user = [Microsoft.Win32.RegistryKey]::OpenBaseKey('CurrentUser', 'Registry64')

try {
    $serverPath = Get-KeyValue $machine $comPath
    # Each version installs into versions\<version>. The COM registration names
    # the current one; without it, fall back to the newest folder present.
    $installedVersions = @(if (Test-Path -LiteralPath $versions -PathType Container) {
        Get-ChildItem -LiteralPath $versions -Directory | Sort-Object { [version]$_.Name } | ForEach-Object Name
    })
    $program = if ($serverPath) { Split-Path -Parent (Split-Path -Parent $serverPath) }
        elseif ($installedVersions.Count) { Join-Path $versions $installedVersions[-1] }
        else { Join-Path $versions 'none' }
    $shim = Join-Path $program 'bin\diy-ime2-tsf-registration.exe'
    $tip = Join-Path $program 'bin\diy_ime2_tsf_developer.dll'
    $manifest = Join-Path $program 'bundle-manifest.json'
    $override = Get-WinDefaultInputMethodOverride
    $inputs = @(foreach ($language in Get-WinUserLanguageList) {
        [ordered]@{ tag = $language.LanguageTag; tips = @($language.InputMethodTips) }
    })
    $manifestHash = $null
    if (Test-Path -LiteralPath $manifest -PathType Leaf) {
        $manifestHash = (Get-FileHash -LiteralPath $manifest -Algorithm SHA256).Hash.ToLowerInvariant()
    }
    $shortcutTargetsLauncher = $null
    if (Test-Path -LiteralPath $shortcut -PathType Leaf) {
        $shell = New-Object -ComObject WScript.Shell
        $shortcutTargetsLauncher = $shell.CreateShortcut($shortcut).TargetPath -ieq (Join-Path $program 'DIY_IME2.exe')
    }

    [ordered]@{
        programDirectoryPresent = Test-Path -LiteralPath $programRoot -PathType Container
        installedVersionDirectories = $installedVersions
        launcherPresent = Test-Path -LiteralPath (Join-Path $program 'DIY_IME2.exe') -PathType Leaf
        registrationHelperPresent = Test-Path -LiteralPath $shim -PathType Leaf
        shortcutPresent = Test-Path -LiteralPath $shortcut -PathType Leaf
        shortcutTargetsLauncher = $shortcutTargetsLauncher
        manifestSha256 = $manifestHash
        machineComPresent = Test-Key $machine $comPath
        machineComTargetsInstalledDll = ($null -ne $serverPath -and $serverPath -ieq $tip -and (Test-Path -LiteralPath $tip -PathType Leaf))
        machineTipPresent = Test-Key $machine $tipPath
        machineJapaneseProfilePresent = Test-Key $machine $profilePath
        userComPresent = Test-Key $user $comPath
        userTipPresent = Test-Key $user $tipPath
        defaultInputMethod = $override.InputMethodTip
        languageInputMethods = $inputs
    } | ConvertTo-Json -Depth 5
} finally {
    $user.Dispose()
    $machine.Dispose()
}
