<#
.SYNOPSIS
    Optimizes Wi-Fi adapter power management, packet coalescing, roaming thresholds, and PCIe ASPM on Windows for low-latency KVM & app sharing.
.DESCRIPTION
    Run as Administrator on a Windows Client or Server connected over Wi-Fi.
#>
param([switch]$NoRestart)

$ErrorActionPreference = "SilentlyContinue"

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Host "Administrator privileges are required to update Wi-Fi adapter settings." -ForegroundColor Red
    exit 1
}

Write-Host "=== Optimizing Wi-Fi Adapter for Low-Latency Streaming ===" -ForegroundColor Yellow

$wifiAdapters = @()
Get-NetAdapter -Physical | Where-Object { $_.Status -eq 'Up' } | ForEach-Object {
    Write-Host "Configuring adapter: $($_.Name) ($($_.InterfaceDescription))"
    Disable-NetAdapterPowerManagement -Name $_.Name -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "RoamAggressiveness" -RegistryValue 0 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "*RoamingAggressiveness" -RegistryValue 1 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "ChannelWidth24" -RegistryValue 0 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "PowerSaveMode" -RegistryValue 0 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "*PacketCoalescing" -RegistryValue 0 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "uAPSDSupport" -RegistryValue 0 -NoRestart -ErrorAction SilentlyContinue
    Set-NetAdapterAdvancedProperty -Name $_.Name -RegistryKeyword "MIMOPowerSaveMode" -RegistryValue 3 -NoRestart -ErrorAction SilentlyContinue

    if ($_.MediaType -match '802\.11|Wireless|Native 802\.11' -or $_.InterfaceDescription -match 'Wi-?Fi|Wireless|WLAN|802\.11') {
        $wifiAdapters += $_.Name
    }
}

# Disable Intel Wi-Fi driver power-saving / background scan spikes (requires adapter restart to take effect)
Get-ChildItem "HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e972-e325-11ce-bfc1-08002be10318}" -ErrorAction SilentlyContinue | ForEach-Object {
    $props = Get-ItemProperty -Path $_.PSPath -ErrorAction SilentlyContinue
    $desc = [string]$props.DriverDesc
    if ($desc -like "*Intel*" -and ($desc -like "*Wireless*" -or $desc -like "*Wi-Fi*")) {
        Write-Host "Applying Intel Wi-Fi driver latency keys on: $desc"
        Set-ItemProperty -Path $_.PSPath -Name "PowerIndex" -Value 0 -Type DWord -ErrorAction SilentlyContinue
        Set-ItemProperty -Path $_.PSPath -Name "SkipOverDtimEnable" -Value 0 -Type DWord -ErrorAction SilentlyContinue
        Set-ItemProperty -Path $_.PSPath -Name "LprxEnable" -Value 0 -Type DWord -ErrorAction SilentlyContinue
        Set-ItemProperty -Path $_.PSPath -Name "ScanWhenAssociated" -Value 0 -Type DWord -ErrorAction SilentlyContinue
    }
}

# Set Wireless Adapter Power Saving (0 = Max Perf) and PCI Express ASPM (0 = Off) on AC & DC while preserving active scheme
powercfg /setacvalueindex SCHEME_CURRENT 19cbb8fa-5279-450e-9fac-8a3d5fedd0c1 12bbebe6-58d6-4636-95bb-3217ef867c1a 0
powercfg /setdcvalueindex SCHEME_CURRENT 19cbb8fa-5279-450e-9fac-8a3d5fedd0c1 12bbebe6-58d6-4636-95bb-3217ef867c1a 0
powercfg /setacvalueindex SCHEME_CURRENT 501a4d13-42af-4429-9fd1-a8218c268e20 ee12f906-d277-404b-b6da-e5fa1a576df5 0
powercfg /setdcvalueindex SCHEME_CURRENT 501a4d13-42af-4429-9fd1-a8218c268e20 ee12f906-d277-404b-b6da-e5fa1a576df5 0
powercfg /setactive SCHEME_CURRENT

# Enable & start Windows qWAVE service for WMM AC_VO Voice QoS prioritization
Set-Service -Name "QWave" -StartupType Automatic -ErrorAction SilentlyContinue
Start-Service -Name "QWave" -ErrorAction SilentlyContinue

# Disable Windows Miracast background listener if present
Set-ItemProperty -Path "HKLM:\SOFTWARE\Microsoft\MiracastReceiver" -Name "Consent" -Value 0 -Type DWord -ErrorAction SilentlyContinue

if (-not $NoRestart -and $wifiAdapters.Count -gt 0) {
    foreach ($adapterName in $wifiAdapters) {
        Write-Host "Restarting Wi-Fi adapter '$adapterName' to apply driver settings..."
        Restart-NetAdapter -Name $adapterName -Confirm:$false -ErrorAction SilentlyContinue
    }
}

Write-Host "`nDone. Prefer a 5 GHz or 6 GHz Wi-Fi band where available for minimal packet jitter." -ForegroundColor Green
