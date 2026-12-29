# Builds and stages the standalone Rust installer payload.
param([string]$OutDir)

$ErrorActionPreference = "Stop"
$rustRoot = Split-Path -Parent $PSScriptRoot
$repoRoot = Split-Path -Parent $rustRoot
$runtime = Join-Path $repoRoot "installer\app_rust"
if ($OutDir) { $OutDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutDir) }

Push-Location $rustRoot
try {
    $metadata = cargo metadata --locked --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $workspace = $metadata | ConvertFrom-Json
    $version = ($workspace.packages | Where-Object name -eq "promirror-app").version
    if (-not $OutDir) { $OutDir = Join-Path $repoRoot "dist\ProMirror-Rust-$version" }

    cargo build --locked --release -p promirror-airplay-bridge --bin promirror-bridge-x86 --target i686-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    cargo build --locked --release -p promirror-app -p promirror-vcam --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $x86 = Join-Path $workspace.target_directory "i686-pc-windows-msvc\release"
    $x64 = Join-Path $workspace.target_directory "x86_64-pc-windows-msvc\release"
    $app = Join-Path $x64 "ProMirror-Rust.exe"
    if ((Get-Item -LiteralPath $app).VersionInfo.FileVersion -ne "$version.0") {
        throw "Built ProMirror executable does not match package version $version."
    }

    $nativeFiles = @(
        "dnssd.dll", "libeay32.dll", "libfdk-aac-0.dll", "libiconv-2.dll",
        "libplist.dll", "libpthread-2.dll", "libshairplay-1.dll", "libxml2.dll",
        "ProMirror-Driver.exe"
    )
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
    foreach ($file in $nativeFiles) {
        Copy-Item -LiteralPath (Join-Path $runtime $file) -Destination $OutDir -Force
    }
    Copy-Item -LiteralPath (Join-Path $runtime "PreDriver") -Destination $OutDir -Recurse -Force
    Copy-Item -LiteralPath $app -Destination (Join-Path $OutDir "ProMirror.exe") -Force
    Copy-Item -LiteralPath (Join-Path $x86 "promirror-bridge-x86.exe") -Destination $OutDir -Force
    Copy-Item -LiteralPath (Join-Path $x64 "promirror_vcam.dll") -Destination $OutDir -Force
    Write-Host "ProMirror $version staged at $OutDir"
} finally {
    Pop-Location
}
