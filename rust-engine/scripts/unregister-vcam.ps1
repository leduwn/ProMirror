# Requires Administrator privileges
# Cleanly unregisters ProMirror Virtual Camera COM DLL (x64)
$ErrorActionPreference = "Stop"

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Error "Please run this script in an Administrator PowerShell window."
    exit 1
}

$clsid = "{7A9E4B2C-6F1D-4E8A-9C3B-5D2F8E1A4B70}"
$regBase = "HKLM:\SOFTWARE\Classes\CLSID\$clsid"

if (Test-Path $regBase) {
    Remove-Item -Path $regBase -Recurse -Force
    Write-Host "[OK] Removed registry key $regBase" -ForegroundColor Green
} else {
    Write-Host "[INFO] Registry key $regBase not present."
}

$installedDll = "C:\ProgramData\ProMirror\promirror_vcam.dll"
if (Test-Path $installedDll) {
    try {
        Remove-Item -Path $installedDll -Force
        Write-Host "[OK] Removed $installedDll" -ForegroundColor Green
    } catch {
        Write-Warning "Could not remove $installedDll (may still be loaded by FrameServer; close camera apps or reboot to delete)."
    }
}
