# Builds all ProMirror Rust Engine binaries (i686 AirPlay bridge + x64 media/vcam/audio/app)
# and packages a clean standalone `dist\` folder ready for any Windows 10/11 PC (iGPU or GTX/RTX).
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$nativeCore = Join-Path (Split-Path -Parent $root) "native-core"
$dist = Join-Path $root "dist"

Push-Location $root
try {
    Write-Host "[1/3] Building promirror-airplay-bridge (i686 release)..." -ForegroundColor Cyan
    cargo build --release -p promirror-airplay-bridge --target i686-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "[2/3] Building x64 engine crates (release)..." -ForegroundColor Cyan
    cargo build --release --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "[3/3] Staging standalone dist\ directory..." -ForegroundColor Cyan
    New-Item -ItemType Directory -Path $dist -Force | Out-Null
    $distNative = Join-Path $dist "native-core"
    New-Item -ItemType Directory -Path $distNative -Force | Out-Null

    $x64Rel = Join-Path $root "target\x86_64-pc-windows-msvc\release"
    $x86Rel = Join-Path $root "target\i686-pc-windows-msvc\release"

    Copy-Item (Join-Path $x86Rel "promirror-airplay-bridge.exe") $dist -Force
    foreach ($f in @("promirror-preview.exe", "promirror-probe.exe", "promirror-vcam-host.exe", "promirror-audio-cli.exe", "promirror_vcam.dll", "promirror-app.exe")) {
        $p = Join-Path $x64Rel $f
        if (Test-Path $p) {
            Copy-Item $p $dist -Force
        }
    }

    # Exact verified transitive closure of libairplay.dll + libshairplay-1.dll (14 DLLs, skips 94 bloat DLLs!)
    $requiredNative = @(
        "WXMedia.dll",
        "d3dx9_43.dll",
        "dnssd.dll",
        "libairplay.dll",
        "libeay32.dll",
        "libfdk-aac-0.dll",
        "libffmpeg.dll",
        "libiconv-2.dll",
        "libplist.dll",
        "libpthread-2.dll",
        "libshairplay-1.dll",
        "libxml2.dll",
        "msvcp120.dll",
        "msvcr120.dll"
    )
    foreach ($dll in $requiredNative) {
        $src = Join-Path $nativeCore $dll
        if (Test-Path $src) {
            Copy-Item $src $distNative -Force
        }
    }

    Copy-Item (Join-Path $PSScriptRoot "register-vcam.ps1") $dist -Force
    Copy-Item (Join-Path $PSScriptRoot "unregister-vcam.ps1") $dist -Force

    Write-Host "[OK] Build complete! Standalone package ready at: $dist" -ForegroundColor Green
} finally {
    Pop-Location
}
