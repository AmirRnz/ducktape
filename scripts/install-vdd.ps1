<#
.SYNOPSIS
    Installs a signed Virtual Display Driver on Windows 11 PC so DuckTape can act as an
    on-demand Smart-Sleep second monitor for your Windows 10 laptop.
.DESCRIPTION
    Supports either:
      1) VirtualDrivers/Virtual-Display-Driver (MIT, open-source, MttVDD via Named Pipe)
      2) Parsec VDD via winget (zero cert prompt, auto-unplug watchdog)
#>
param(
    [ValidateSet("MttVDD", "ParsecVDD")]
    [string]$Driver = "MttVDD"
)

$ErrorActionPreference = "Stop"
Write-Host "=== DuckTape Virtual Display Setup ($Driver) ===" -ForegroundColor Yellow

if ($Driver -eq "ParsecVDD") {
    Write-Host "Installing Parsec Virtual Display Driver via winget..."
    winget install --id Parsec.ParsecVDD -e --accept-source-agreements --accept-package-agreements
    Write-Host "Done! Restart DuckTape or click Refresh Monitors in Settings." -ForegroundColor Green
    exit 0
}

# MttVDD (VirtualDrivers/Virtual-Display-Driver)
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Host "Administrator privileges are required to install MttVDD. Relaunching elevated..." -ForegroundColor Cyan
    Start-Process powershell -Verb RunAs -ArgumentList "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Driver $Driver"
    exit 0
}

$dest = "$env:ProgramFiles\DuckTape\vdd"
New-Item -ItemType Directory -Force -Path $dest | Out-Null

Write-Host "Fetching latest VirtualDrivers/Virtual-Display-Driver release metadata..."
$release = Invoke-RestMethod -Uri "https://api.github.com/repos/VirtualDrivers/Virtual-Display-Driver/releases/latest" -Headers @{ "User-Agent" = "DuckTape-Installer" }
$asset = $release.assets | Where-Object { $_.name -match "x64.*\.zip$" -and $_.name -notmatch "ARM64" } | Select-Object -First 1
if (-not $asset) {
    $asset = $release.assets | Where-Object { $_.name -match "\.zip$" } | Select-Object -First 1
}
if (-not $asset) {
    throw "Could not find a ZIP release asset for Virtual-Display-Driver."
}

$zipPath = Join-Path $env:TEMP $asset.name
Write-Host "Downloading $($asset.name)..."
Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $zipPath
Expand-Archive -Path $zipPath -DestinationPath $dest -Force
Remove-Item $zipPath -Force -ErrorAction SilentlyContinue

$inf = Get-ChildItem -Path $dest -Recurse -Filter "*.inf" | Select-Object -First 1
$cer = Get-ChildItem -Path $dest -Recurse -Filter "*.cer" | Select-Object -First 1
if ($cer) {
    Write-Host "Importing driver publisher certificate ($($cer.Name)) to LocalMachine\TrustedPublisher..."
    Import-Certificate -FilePath $cer.FullName -CertStoreLocation "Cert:\LocalMachine\TrustedPublisher" | Out-Null
    Import-Certificate -FilePath $cer.FullName -CertStoreLocation "Cert:\LocalMachine\Root" | Out-Null
}
if (-not $inf) {
    throw "No .inf file found inside extracted Virtual-Display-Driver archive."
}

Write-Host "Installing driver $($inf.FullName) via pnputil..."
pnputil.exe /add-driver $inf.FullName /install
Write-Host "`nMttVDD installed! Open Windows Display Settings to position your virtual laptop monitor." -ForegroundColor Green
Write-Host "Tip: Set the virtual monitor resolution to match your Windows 10 laptop and scaling to 100%." -ForegroundColor Cyan
