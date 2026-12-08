param([switch]$RequireClean, [switch]$RequireWebView2Absent)

$ErrorActionPreference = 'Stop'
if (![Environment]::Is64BitProcess -or $env:PROCESSOR_ARCHITECTURE -ne 'AMD64') {
    throw 'Run the baseline check in native x64 Windows PowerShell.'
}

function Get-WebView2Version([string]$Path) {
    if (!(Test-Path -LiteralPath $Path)) { return $null }
    $registered = (Get-Item -LiteralPath $Path).GetValue('pv')
    if ($null -eq $registered -or [string]::IsNullOrWhiteSpace($registered)) { return $null }
    $version = $null
    if ($registered -isnot [string] -or ![version]::TryParse($registered, [ref]$version)) {
        throw 'WebView2 Runtime registration has an unreadable version.'
    }
    if ($version -eq [version]'0.0.0.0') { return $null }
    return $version.ToString()
}

$runtimeClient = 'Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
$machineVersion = Get-WebView2Version "HKLM:\SOFTWARE\WOW6432Node\$runtimeClient"
$userVersion = Get-WebView2Version "HKCU:\SOFTWARE\$runtimeClient"
$webViewOverrides = @(Get-ChildItem Env: | Where-Object Name -Like 'WEBVIEW2_*' | Select-Object -ExpandProperty Name)

$commands = @('git.exe', 'cargo.exe', 'rustc.exe', 'rustup.exe', 'node.exe', 'npm.cmd')
$toolsOnPath = @(Get-Command -Name $commands -CommandType Application -ErrorAction SilentlyContinue |
    Select-Object -ExpandProperty Name -Unique | Sort-Object)
$commonInstalls = @(
    @{Tool = 'Git'; Path = (Join-Path $env:ProgramFiles 'Git\cmd\git.exe')}
    @{Tool = 'Git'; Path = (Join-Path $env:LOCALAPPDATA 'Programs\Git\cmd\git.exe')}
    @{Tool = 'Rust'; Path = (Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe')}
    @{Tool = 'Node.js'; Path = (Join-Path $env:ProgramFiles 'nodejs\node.exe')}
)
$toolsAtKnownPaths = @($commonInstalls | Where-Object { Test-Path -LiteralPath $_.Path -PathType Leaf } |
    ForEach-Object { $_.Tool } | Sort-Object -Unique)
$uninstallRoots = @(
    'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall',
    'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall',
    'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall'
)
$registeredTools = @(foreach ($root in $uninstallRoots) {
    if (!(Test-Path -LiteralPath $root)) { continue }
    foreach ($key in Get-ChildItem -LiteralPath $root) {
        $displayName = $key.GetValue('DisplayName')
        if ($displayName -match '^(Git( version| for Windows|$)|Node\.js\b|Rustup\b|Rust toolchain\b)') {
            $displayName
        }
    }
})

$os = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
$elevated = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

[ordered]@{
    windowsEdition = $os.EditionID
    windowsRelease = $os.DisplayVersion
    windowsBuild = "$($os.CurrentBuild).$($os.UBR)"
    elevated = $elevated
    webView2MachineVersion = $machineVersion
    webView2UserVersion = $userVersion
    webView2OverrideNames = $webViewOverrides
    developerToolsOnPath = $toolsOnPath
    developerToolsAtKnownPaths = $toolsAtKnownPaths
    registeredDeveloperTools = @($registeredTools | Sort-Object -Unique)
} | ConvertTo-Json

if ($RequireClean -and ($elevated -or $webViewOverrides.Count -or
    $toolsOnPath.Count -or $toolsAtKnownPaths.Count -or $registeredTools.Count)) {
    throw 'Use a dedicated Windows installation with no detected developer tools, no WebView2 overrides, and a non-elevated test session.'
}
if ($RequireWebView2Absent -and ($machineVersion -or $userVersion -or $webViewOverrides.Count)) {
    throw 'The WebView2 absence test requires no registered Runtime and no WebView2 overrides.'
}
