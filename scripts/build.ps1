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

$vddVersion = "26.12.3"
$vddUrl = "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/$vddVersion/VirtualDisplayDriver-x64.Driver.Only.zip"
$vddExpectedSha256 = "9238068C6288E05445381E7BFB111D71E1A554D44F5F9293D5156D181C83C066"
$vddCacheDir = Join-Path $targetDir "vdd_$vddVersion"

function Ensure-SignedVddPayload {
    $reqFiles = @("MttVDD.cat", "MttVDD.dll", "MttVDD.inf", "vdd_settings.xml")
    $allPresent = $true
    foreach ($f in $reqFiles) {
        if (-not (Test-Path (Join-Path $vddCacheDir $f))) { $allPresent = $false; break }
    }
    if ($allPresent) {
        $env:DUCKTAPE_VDD_DIR = $vddCacheDir
        return
    }
    Write-Host "Fetching signed MIT Virtual Display Driver v$vddVersion..."
    New-Item -ItemType Directory -Force -Path $vddCacheDir | Out-Null
    $zipPath = Join-Path $vddCacheDir "VirtualDisplayDriver-x64.Driver.Only.zip"
    Invoke-WebRequest -UseBasicParsing -Uri $vddUrl -OutFile $zipPath
    $actualHash = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToUpperInvariant()
    if ($actualHash -ne $vddExpectedSha256) {
        Remove-Item -Force $zipPath -ErrorAction SilentlyContinue
        throw "Virtual Display Driver SHA-256 mismatch! Expected $vddExpectedSha256, got $actualHash"
    }
    Expand-Archive -Force -Path $zipPath -DestinationPath $vddCacheDir
    Remove-Item -Force $zipPath -ErrorAction SilentlyContinue
    $env:DUCKTAPE_VDD_DIR = $vddCacheDir
}

Push-Location $root
try {
    if ($Test) {
        cargo test --workspace
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
    if ($Release) {
        Ensure-SignedVddPayload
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
