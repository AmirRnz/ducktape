<#
.SYNOPSIS
    Optimizes Wi-Fi adapter power management and roaming thresholds on Windows for low-latency KVM & display streaming.
.DESCRIPTION
    Run as Administrator on a Windows Client or Server connected over Wi-Fi.
#>
$ErrorActionPreference = "SilentlyContinue"

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Host "Administrator privileges are required to update Wi-Fi adapter settings." -ForegroundColor Red
    exit 1
}

Write-Host "=== Optimizing Wi-Fi Adapter for Low-Latency Streaming ===" -ForegroundColor Yellow

Get-NetAdapter -Physical | Where-Object { $_.Status -eq 'Up' } | ForEach-Object {
    Write-Host "Configuring adapter: $($_.Name) ($($_.InterfaceDescription))"
    Disable-NetAdapterPowerManagement -Name $_.Name -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "RoamAggressiveness" -RegistryValue 1 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "*RoamingAggressiveness" -RegistryValue 1 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "PowerSaveMode" -RegistryValue 0 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "MIMOPowerSaveMode" -RegistryValue 3 -NoRestart -ErrorAction SilentlyContinue
}

# Switch to High Performance power plan while plugged in
powercfg /setactive 8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c

# Disable Windows Miracast background listener if present
Set-ItemProperty -Path "HKLM:\SOFTWARE\Microsoft\MiracastReceiver" -Name "Consent" -Value 0 -Type DWord -ErrorAction SilentlyContinue

Write-Host "`nDone. Prefer a 5 GHz or 6 GHz Wi-Fi band where available for minimal packet jitter." -ForegroundColor Green
