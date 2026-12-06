# Register this folder's test IME (Stage C) for all users of this PC. Run from an elevated
# Windows PowerShell (Run as administrator). It changes only the DIY IME test CLSID and its
# TSF profile; Uninstall-DIYIME.ps1 removes both. Keep the application folder in place while
# the IME is registered (applications load bin\diy_ime2_tsf_stage_c.dll from it).
[CmdletBinding()]
param([switch]$Force)
$ErrorActionPreference = 'Stop'
if (-not [Environment]::Is64BitProcess) { throw 'Use 64-bit Windows PowerShell.' }
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this script from Windows PowerShell started with "Run as administrator".'
}
$application = Split-Path -Parent $PSScriptRoot
$dll = Join-Path $application 'bin\diy_ime2_tsf_stage_c.dll'
$tool = Join-Path $application 'bin\diy-ime2-tsf-test-profile.exe'
foreach ($file in @($dll, $tool, (Join-Path $application 'bin\diy-ime2-external-host.exe'))) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing $file. Extract the whole package first." }
}
$service = '{EECF857D-82EB-4C57-9592-257F6ECF62F1}'
$classKey = "HKLM:\Software\Classes\CLSID\$service"
$serverKey = Join-Path $classKey 'InprocServer32'
if (Test-Path -LiteralPath $serverKey) {
    $current = (Get-Item -LiteralPath $serverKey).GetValue('')
    if ($current -ne $dll -and -not $Force) {
        throw "Another DIY IME test build is registered ($current). Run its Uninstall-DIYIME.ps1 first, or pass -Force to repoint it here."
    }
} else {
    New-Item -Path $classKey -Force | Out-Null
    New-Item -Path $serverKey -Force | Out-Null
}
Set-Item -LiteralPath $serverKey -Value $dll
New-ItemProperty -LiteralPath $serverKey -Name 'ThreadingModel' -PropertyType String -Value 'Apartment' -Force | Out-Null
& $tool register
if ($LASTEXITCODE -ne 0) { throw "TSF profile registration failed ($LASTEXITCODE)." }
Write-Output "Registered DIY IME from $application"
Write-Output 'Sign-in is not required. Choose "DIY IME Stage A (test)" from the Japanese input list (Win+Space).'
