<#
.SYNOPSIS
    Installs the signed MttVDD Virtual Display Driver on the DuckTape Server PC.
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
    Write-Host "Done." -ForegroundColor Green
    exit 0
}

# Prefer native DuckTape installer command when ducktape.exe is present nearby
$candidates = @(
    (Join-Path (Split-Path -Parent $PSScriptRoot) "ducktape.exe"),
    (Join-Path $PSScriptRoot "ducktape.exe"),
    "$env:ProgramFiles\DuckTape\ducktape.exe"
)
$dtExe = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if ($dtExe) {
    $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $isAdmin) {
        Start-Process -FilePath $dtExe -Verb RunAs -ArgumentList "--install-vdd" -Wait
    } else {
        & $dtExe --install-vdd
    }
    exit $LASTEXITCODE
}

Write-Host "ducktape.exe not found; ensure you run this from the DuckTape installation folder." -ForegroundColor Red
exit 1
