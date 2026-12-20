<#
.SYNOPSIS
    Builds PengVIn natively for Windows x86-64 (Intel AVX2/FMA/Hybrid P+E cores + NVIDIA RTX).

.DESCRIPTION
    Compiles PengVIn with native Windows APIs, Vulkan 1.3+, NVIDIA Reflex (VK_NV_low_latency2),
    hardware ray queries (VK_KHR_ray_query), event-driven WASAPI shared-mode audio, XInput,
    and Intel AVX2 fast paths.

.PARAMETER Native
    Use `-C target-cpu=native` instead of the portable AVX2/FMA baseline (`x86-64-v3`).

.PARAMETER Gnu
    Build with the `x86_64-pc-windows-gnu` (MinGW-w64) toolchain instead of MSVC.

.PARAMETER Gui
    Include the optional launcher GUI (`--features launcher`).

.PARAMETER Release
    Build an optimized release binary with LTO (default: true).
#>
param(
    [switch]$Native,
    [switch]$Gnu,
    [switch]$Gui,
    [switch]$DebugBuild
)

$ErrorActionPreference = "Stop"

$target = if ($Gnu) { "x86_64-pc-windows-gnu" } else { "x86_64-pc-windows-msvc" }
$cpu = if ($Native) { "native" } else { "x86-64-v3" }

$rustflags = "-C target-cpu=$cpu"
if (-not $DebugBuild) {
    $rustflags = "$rustflags -C codegen-units=1"
}
$env:RUSTFLAGS = $rustflags

$argsList = @("build", "--target", $target, "-p", "pengvin")
if (-not $DebugBuild) {
    $argsList += "--release"
}
if (-not $Gui) {
    $argsList += "--no-default-features"
}

Write-Host "==> Target: $target | RUSTFLAGS: $env:RUSTFLAGS" -ForegroundColor Cyan
Write-Host "==> Running: cargo $($argsList -join ' ')" -ForegroundColor Cyan
& cargo @argsList
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$profile = if ($DebugBuild) { "debug" } else { "release" }
$exe = Join-Path $PSScriptRoot "target\$target\$profile\pengvin.exe"
if (Test-Path $exe) {
    $tool = Get-Command 'spirv-opt.exe' -ErrorAction SilentlyContinue
    if ($tool) {
        & "$PSScriptRoot\scripts\stage-spirv-tools.ps1" -Bin (Split-Path $tool.Source) -Destination (Split-Path $exe)
    } else {
        Write-Warning 'Install SPIRV-Tools to enable isolated AMD compute shader validation.'
    }
    $sizeMb = [Math]::Round((Get-Item $exe).Length / 1MB, 2)
    Write-Host "==> Built $exe ($sizeMb MiB)" -ForegroundColor Green
    Write-Host "==> Ensure latest NVIDIA Game Ready/Studio driver (Vulkan 1.3+) is installed." -ForegroundColor Yellow
}
