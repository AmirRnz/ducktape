<#
.SYNOPSIS
    Optimizes an old Windows 10 laptop's Wi-Fi adapter and power plan for near-zero KVM & display latency.
    Run once as Administrator on the Windows 10 laptop.
#>
$ErrorActionPreference = "SilentlyContinue"

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Host "Please run this script as Administrator on your Windows 10 laptop." -ForegroundColor Red
    exit 1
}

Write-Host "=== Optimizing Windows 10 Laptop for DuckTape Low-Latency Wi-Fi ===" -ForegroundColor Yellow

# 1. Disable NIC power saving ("Allow computer to turn off this device to save power")
Get-NetAdapter -Physical | Where-Object { $_.Status -eq 'Up' } | ForEach-Object {
    Write-Host "Configuring adapter: $($_.Name) ($($_.InterfaceDescription))"
    Disable-NetAdapterPowerManagement -Name $_.Name -NoRestart -ErrorAction SilentlyContinue
    # Lower roaming aggressiveness & disable power-save keywords where supported by driver
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "RoamAggressiveness" -RegistryValue 1 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "*RoamingAggressiveness" -RegistryValue 1 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "PowerSaveMode" -RegistryValue 0 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "MIMOPowerSaveMode" -RegistryValue 3 -NoRestart -ErrorAction SilentlyContinue
}

# 2. Switch to High Performance power plan while plugged in
powercfg /setactive 8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c

# 3. Disable Windows Miracast ("Projecting to this PC") background listener if enabled
Set-ItemProperty -Path "HKLM:\SOFTWARE\Microsoft\MiracastReceiver" -Name "Consent" -Value 0 -Type DWord -ErrorAction SilentlyContinue

Write-Host "`nDone! Keep your laptop on 5 GHz Wi-Fi if supported (or disable Bluetooth if stuck on 2.4 GHz)." -ForegroundColor Green
