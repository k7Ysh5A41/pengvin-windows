# Keep the tool and its runtime DLLs separate from the game's loader.
param(
    [Parameter(Mandatory)] [string]$Bin,
    [Parameter(Mandatory)] [string]$Destination
)
$ErrorActionPreference = 'Stop'
$dir = Join-Path $Destination 'deps\spirv-tools'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
Copy-Item -LiteralPath (Join-Path $Bin 'spirv-opt.exe') -Destination $dir -Force
foreach ($name in 'libSPIRV-Tools.dll','libSPIRV-Tools-opt.dll','libstdc++-6.dll','libgcc_s_seh-1.dll','libwinpthread-1.dll') {
    $path = Join-Path $Bin $name
    if (Test-Path -LiteralPath $path) {
        Copy-Item -LiteralPath $path -Destination $dir -Force
    }
}
$licenses = Join-Path (Split-Path $Bin) 'share\licenses'
foreach ($package in 'spirv-tools','libstdc++','libgcc','libwinpthread') {
    $from = Join-Path $licenses $package
    if (Test-Path -LiteralPath $from) {
        $to = Join-Path $dir "licenses\$package"
        New-Item -ItemType Directory -Force -Path $to | Out-Null
        Get-ChildItem -LiteralPath $from -File | Copy-Item -Destination $to -Force
    }
}
