# Requires Administrator privileges
# Registers ProMirror Virtual Camera COM DLL (x64) for Windows 11 MFCreateVirtualCamera
param(
    [string]$DllPath = "$PSScriptRoot\..\target\x86_64-pc-windows-msvc\release\promirror_vcam.dll"
)

$ErrorActionPreference = "Stop"

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Error "Please run this script in an Administrator PowerShell window."
    exit 1
}

if (-not (Test-Path $DllPath)) {
    $debugFallback = "$PSScriptRoot\..\target\x86_64-pc-windows-msvc\debug\promirror_vcam.dll"
    if (Test-Path $debugFallback) {
        $DllPath = $debugFallback
    } else {
        Write-Error "promirror_vcam.dll not found at: $DllPath. Build with 'cargo build --release -p promirror-vcam' first."
        exit 1
    }
}

$resolvedSrc = (Resolve-Path $DllPath).Path
$installDir = "C:\ProgramData\ProMirror"
$installedDll = Join-Path $installDir "promirror_vcam.dll"

New-Item -ItemType Directory -Path $installDir -Force | Out-Null

# Grant Windows FrameServer (LOCAL SERVICE) Modify on folder so it can write consumer_heartbeat_qpc
# into vcam_frames.shm, AppContainer (ALL APPLICATION PACKAGES) RX, and Authenticated Users Modify.
& icacls $installDir /grant "*S-1-5-19:(OI)(CI)(M)" "*S-1-15-2-1:(OI)(CI)(RX)" "*S-1-5-11:(OI)(CI)(M)" /T | Out-Null

Copy-Item -Path $resolvedSrc -Destination $installedDll -Force
& icacls $installedDll /grant "*S-1-5-19:(RX)" "*S-1-15-2-1:(RX)" "*S-1-5-11:(RX)" | Out-Null

$clsids = @(
    @{ Id = "{7A9E4B2C-6F1D-4E8A-9C3B-5D2F8E1A4B70}"; Name = "ProMirror Video Source" },
    @{ Id = "{7A9E4B2C-6F1D-4E8A-9C3B-5D2F8E1A4B71}"; Name = "ProMirror Video 2 Source" },
    @{ Id = "{7A9E4B2C-6F1D-4E8A-9C3B-5D2F8E1A4B72}"; Name = "ProMirror Video 3 Source" },
    @{ Id = "{7A9E4B2C-6F1D-4E8A-9C3B-5D2F8E1A4B73}"; Name = "ProMirror Video 4 Source" }
)

foreach ($c in $clsids) {
    $regBase = "HKLM:\SOFTWARE\Classes\CLSID\$($c.Id)"
    $inproc  = "$regBase\InprocServer32"
    New-Item -Path $regBase -Force | Out-Null
    Set-ItemProperty -Path $regBase -Name "(Default)" -Value $c.Name
    New-Item -Path $inproc -Force | Out-Null
    Set-ItemProperty -Path $inproc -Name "(Default)" -Value $installedDll
    Set-ItemProperty -Path $inproc -Name "ThreadingModel" -Value "Both"
}

Write-Host "[OK] Registered 4 ProMirror Virtual Cameras (ProMirror Video .. ProMirror Video 4):" -ForegroundColor Green
Write-Host "     DLL   : $installedDll"
Write-Host "     Ready for Multi-Device OBS Studio, TikTok LIVE Studio, and Windows Camera!"
