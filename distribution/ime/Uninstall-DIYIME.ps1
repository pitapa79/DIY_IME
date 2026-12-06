# Remove the DIY IME test registration made by Install-DIYIME.ps1. Run from an elevated
# Windows PowerShell. Applications that already loaded the DLL keep it until they exit.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this script from Windows PowerShell started with "Run as administrator".'
}
$application = Split-Path -Parent $PSScriptRoot
$tool = Join-Path $application 'bin\diy-ime2-tsf-test-profile.exe'
& $tool remove
if ($LASTEXITCODE -ne 0) { Write-Warning "TSF profile removal reported $LASTEXITCODE." }
$service = '{EECF857D-82EB-4C57-9592-257F6ECF62F1}'
$classKey = "HKLM:\Software\Classes\CLSID\$service"
if (Test-Path -LiteralPath $classKey) { Remove-Item -LiteralPath $classKey -Recurse }
Write-Output 'Removed the DIY IME test registration. Your data in %LOCALAPPDATA%\DIY_IME2 is kept.'
