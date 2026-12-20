param(
    [switch]$Release,
    [switch]$Test
)

$ErrorActionPreference = "Stop"
$mingwBin = "C:\msys64\mingw64\bin"
if (Test-Path $mingwBin) {
    $env:PATH = "$mingwBin;$env:PATH"
}

$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if ($Test) {
        cargo test --workspace
    }
    if ($Release) {
        cargo build --release
        New-Item -ItemType Directory -Force -Path "$root\dist" | Out-Null
        Copy-Item "$root\target\x86_64-pc-windows-gnu\release\ducktape.exe" "$root\dist\ducktape.exe" -Force
        Write-Host "Built dist\ducktape.exe ($((Get-Item "$root\dist\ducktape.exe").Length) bytes)"
    }
    if (-not $Release -and -not $Test) {
        cargo build
    }
} finally {
    Pop-Location
}
