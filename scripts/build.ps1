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
$targetDir = if ($env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR
} elseif ((Get-PSDrive C).Free -lt 3GB -and (Test-Path "E:\")) {
    "E:\DuckTape_target"
} else {
    "$root\target"
}
$env:CARGO_TARGET_DIR = $targetDir
if (-not $env:CARGO_BUILD_JOBS) {
    $env:CARGO_BUILD_JOBS = "1"
}

function Copy-ReleaseBinary {
    param([string]$Src, [string]$Dst)
    try {
        Copy-Item $Src $Dst -Force
    } catch [System.IO.IOException] {
        $backup = "$Dst.$(Get-Date -Format 'HHmmss').old"
        Write-Warning "Locked target $Dst; moving running copy to $backup"
        Move-Item $Dst $backup -Force
        Copy-Item $Src $Dst -Force
    }
}

Push-Location $root
try {
    if ($Test) {
        cargo test --workspace
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
    if ($Release) {
        New-Item -ItemType Directory -Force -Path "$root\dist" | Out-Null
        # 1. Build ducktape.exe first so ducktape-setup embeds the freshly built binary
        cargo build --release -p ducktape-app
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        Copy-ReleaseBinary "$targetDir\x86_64-pc-windows-gnu\release\ducktape.exe" "$root\dist\ducktape.exe"

        # 2. Build self-extracting installer DuckTape-Setup.exe
        cargo build --release -p ducktape-setup
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        Copy-ReleaseBinary "$targetDir\x86_64-pc-windows-gnu\release\DuckTape-Setup.exe" "$root\dist\DuckTape-Setup.exe"

        Write-Host ("Built dist\ducktape.exe ({0:N0} bytes)" -f (Get-Item "$root\dist\ducktape.exe").Length)
        Write-Host ("Built dist\DuckTape-Setup.exe ({0:N0} bytes)" -f (Get-Item "$root\dist\DuckTape-Setup.exe").Length)
    }
    if (-not $Release -and -not $Test) {
        cargo build --workspace
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
} finally {
    Pop-Location
}
