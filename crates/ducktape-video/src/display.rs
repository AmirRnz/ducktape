use std::time::{Duration, Instant};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_ADAPTER_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
    QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig, SDC_ALLOW_CHANGES, SDC_APPLY,
    SDC_USE_SUPPLIED_DISPLAY_CONFIG, SetDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplayMonitors,
    EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::core::{BOOL, PCWSTR};

const MONITORINFOF_PRIMARY_U32: u32 = 1;
const DISPLAYCONFIG_PATH_ACTIVE: u32 = 1;
const DISPLAYCONFIG_PATH_MODE_IDX_INVALID: u32 = 0xFFFF_FFFF;

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub device_name: String,
    pub adapter_name: String,
    pub rect: RECT,
    pub work_rect: RECT,
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u32,
    pub is_primary: bool,
    pub is_virtual: bool,
}

#[derive(Clone, Debug)]
pub enum VirtualDisplayStatus {
    /// Virtual display is currently attached and active on the desktop.
    Attached(MonitorInfo),
    /// Virtual display driver is installed and detached (standby), ready for ~30 ms on-demand attach.
    StandbyInstalled,
    /// No virtual display driver detected.
    NotInstalled,
}

fn wide_buf_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Detect known Windows virtual / indirect display adapters (e.g., VirtualDrivers VDD, Parsec VDD).
pub fn is_virtual_display_strings(adapter: &str, monitor: &str) -> bool {
    let a = adapter.to_ascii_lowercase();
    let m = monitor.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "virtual display",
        "virtual monitor",
        "vdd by mtt",
        "mtt1337",
        "mttvdd",
        "iddsample",
        "iddcx",
        "indirect display",
        "parsec virtual",
        "usbmmidd",
        "spacedesk",
        "amyuni",
        "suda",
        "vdd",
    ];
    PATTERNS.iter().any(|p| a.contains(p) || m.contains(p))
}

fn is_virtual_display_path(p: &DISPLAYCONFIG_PATH_INFO) -> bool {
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    target.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    target.header.adapterId = p.targetInfo.adapterId;
    target.header.id = p.targetInfo.id;

    let mut friendly = String::new();
    let mut mon_path = String::new();
    if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } == 0 {
        friendly = wide_buf_to_string(&target.monitorFriendlyDeviceName);
        mon_path = wide_buf_to_string(&target.monitorDevicePath);
    }
    if is_virtual_display_strings(&friendly, &mon_path) {
        return true;
    }

    let mut adapter = DISPLAYCONFIG_ADAPTER_NAME::default();
    adapter.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME;
    adapter.header.size = std::mem::size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32;
    adapter.header.adapterId = p.sourceInfo.adapterId;
    if unsafe { DisplayConfigGetDeviceInfo(&mut adapter.header) } == 0 {
        let ap = wide_buf_to_string(&adapter.adapterDevicePath);
        if is_virtual_display_strings(&ap, &friendly) {
            return true;
        }
    }
    false
}

fn query_display_paths(flags: windows::Win32::Devices::Display::QUERY_DISPLAY_CONFIG_FLAGS) -> Result<Vec<DISPLAYCONFIG_PATH_INFO>, String> {
    let mut num_paths = 0u32;
    let mut num_modes = 0u32;
    let rc = unsafe { GetDisplayConfigBufferSizes(flags, &mut num_paths, &mut num_modes) };
    if rc != ERROR_SUCCESS {
        return Err(format!("GetDisplayConfigBufferSizes failed: {rc:?}"));
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
    let rc = unsafe {
        QueryDisplayConfig(
            flags,
            &mut num_paths,
            paths.as_mut_ptr(),
            &mut num_modes,
            modes.as_mut_ptr(),
            None,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(format!("QueryDisplayConfig failed: {rc:?}"));
    }
    paths.truncate(num_paths as usize);
    Ok(paths)
}

fn reset_mode_indices(p: &mut DISPLAYCONFIG_PATH_INFO) {
    p.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
    p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
}

/// Report whether a virtual display driver is attached, installed in standby (detached), or absent.
pub fn virtual_display_status() -> VirtualDisplayStatus {
    if let Some(m) = secondary_parking_monitor()
        && m.is_virtual
    {
        return VirtualDisplayStatus::Attached(m);
    }
    if let Ok(paths) = query_display_paths(QDC_ALL_PATHS)
        && paths
            .iter()
            .any(|p| p.targetInfo.targetAvailable.as_bool() && is_virtual_display_path(p))
    {
        return VirtualDisplayStatus::StandbyInstalled;
    }
    VirtualDisplayStatus::NotInstalled
}

/// Surgically attach ONLY the installed virtual display path (leaving all physical monitors
/// untouched and without overwriting Windows' permanent display topology database).
pub fn attach_virtual_display() -> Result<MonitorInfo, String> {
    if let Some(m) = secondary_parking_monitor()
        && m.is_virtual
    {
        return Ok(m);
    }

    let paths = query_display_paths(QDC_ALL_PATHS)?;
    let mut new_paths: Vec<DISPLAYCONFIG_PATH_INFO> = Vec::with_capacity(4);
    let mut has_vdd = false;

    for mut p in paths.iter().copied() {
        if (p.flags & DISPLAYCONFIG_PATH_ACTIVE) != 0 {
            if is_virtual_display_path(&p) {
                has_vdd = true;
            }
            reset_mode_indices(&mut p);
            new_paths.push(p);
        }
    }

    if !has_vdd {
        let Some(mut vdd_path) = paths
            .iter()
            .copied()
            .find(|p| p.targetInfo.targetAvailable.as_bool() && is_virtual_display_path(p))
        else {
            return Err("No virtual display path available to attach".into());
        };
        vdd_path.flags |= DISPLAYCONFIG_PATH_ACTIVE;
        reset_mode_indices(&mut vdd_path);
        new_paths.push(vdd_path);
    }

    let rc = unsafe {
        SetDisplayConfig(
            Some(&new_paths),
            None,
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
        )
    };
    if rc != 0 {
        return Err(format!("SetDisplayConfig attach failed: error {rc}"));
    }

    let deadline = Instant::now() + Duration::from_millis(1600);
    while Instant::now() < deadline {
        if let Some(m) = secondary_parking_monitor()
            && m.is_virtual
        {
            return Ok(m);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    secondary_parking_monitor()
        .filter(|m| m.is_virtual)
        .ok_or_else(|| "Virtual display attached but did not enumerate in time".into())
}

/// Surgically detach ONLY active virtual display paths while leaving all physical displays intact.
/// Refuses to detach if no physical display is currently active (e.g., monitor asleep or headless).
pub fn detach_virtual_display() -> Result<bool, String> {
    let active_paths = query_display_paths(QDC_ONLY_ACTIVE_PATHS)?;
    let mut physical_paths: Vec<DISPLAYCONFIG_PATH_INFO> = Vec::with_capacity(active_paths.len());
    let mut found_virtual = false;

    for mut p in active_paths {
        if is_virtual_display_path(&p) {
            found_virtual = true;
        } else {
            reset_mode_indices(&mut p);
            physical_paths.push(p);
        }
    }

    if !found_virtual {
        return Ok(false);
    }
    if physical_paths.is_empty() {
        return Ok(false);
    }

    let rc = unsafe {
        SetDisplayConfig(
            Some(&physical_paths),
            None,
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
        )
    };
    if rc != 0 {
        return Err(format!("SetDisplayConfig detach failed: error {rc}"));
    }
    Ok(true)
}

fn query_adapter_and_virtual(device_name_w: &[u16]) -> (String, bool) {
    let mut adapter_name = String::new();
    let mut monitor_name = String::new();
    let target_name = wide_buf_to_string(device_name_w);

    unsafe {
        let mut idx = 0u32;
        loop {
            let mut dd = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if !EnumDisplayDevicesW(PCWSTR::null(), idx, &mut dd, 0).as_bool() {
                break;
            }
            if wide_buf_to_string(&dd.DeviceName).eq_ignore_ascii_case(&target_name) {
                adapter_name = wide_buf_to_string(&dd.DeviceString);
                let mut mon = DISPLAY_DEVICEW {
                    cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                if EnumDisplayDevicesW(PCWSTR(dd.DeviceName.as_ptr()), 0, &mut mon, 0).as_bool() {
                    monitor_name = wide_buf_to_string(&mon.DeviceString);
                }
                break;
            }
            idx += 1;
            if idx >= 64 {
                break;
            }
        }
    }

    let is_virtual = is_virtual_display_strings(&adapter_name, &monitor_name);
    (adapter_name, is_virtual)
}

/// Enumerate all currently attached displays (physical, dummy-plug, or virtual IddCx).
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let mut monitors: Vec<MonitorInfo> = Vec::new();
    unsafe extern "system" fn callback(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let out = unsafe { &mut *(data.0 as *mut Vec<MonitorInfo>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(hmon, (&mut mi as *mut MONITORINFOEXW).cast()) }.as_bool() {
            let device_name = wide_buf_to_string(&mi.szDevice);
            let (adapter_name, is_virtual) = query_adapter_and_virtual(&mi.szDevice);
            let r = mi.monitorInfo.rcMonitor;
            let w = (r.right - r.left).max(1) as u16;
            let h = (r.bottom - r.top).max(1) as u16;
            let mut dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let refresh_hz = if unsafe {
                EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm)
            }
            .as_bool()
            {
                dm.dmDisplayFrequency.max(60)
            } else {
                60
            };
            out.push(MonitorInfo {
                device_name,
                adapter_name,
                rect: r,
                work_rect: mi.monitorInfo.rcWork,
                width: w,
                height: h,
                refresh_hz,
                is_primary: (mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY_U32) != 0,
                is_virtual,
            });
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM((&mut monitors as *mut Vec<MonitorInfo>) as isize),
        );
    }
    monitors
}

pub fn primary_monitor() -> Option<MonitorInfo> {
    let mons = enumerate_monitors();
    mons.iter()
        .find(|m| m.is_primary)
        .cloned()
        .or_else(|| mons.into_iter().next())
}

/// Select the best currently active secondary display for off-screen window parking.
/// Prefers virtual/IddCx displays (e.g., VirtualDrivers VDD) when multiple secondary displays exist,
/// otherwise picks the first non-primary display (such as an HDMI/DP dummy plug or extra monitor).
pub fn secondary_parking_monitor() -> Option<MonitorInfo> {
    let mons = enumerate_monitors();
    mons.iter()
        .find(|m| !m.is_primary && m.is_virtual)
        .cloned()
        .or_else(|| mons.into_iter().find(|m| !m.is_primary))
}

#[cfg(test)]
mod tests {
    use super::is_virtual_display_strings;

    #[test]
    fn detects_known_virtual_display_adapters() {
        assert!(is_virtual_display_strings("Virtual Display Driver", "HDR Virtual Display"));
        assert!(is_virtual_display_strings("VDD by MTT", r"\\?\DISPLAY#MTT1337#1"));
        assert!(is_virtual_display_strings("Parsec Virtual Display Adapter", "Generic PnP Monitor"));
        assert!(is_virtual_display_strings("IddSampleDriver Device", "Generic Non-PnP Monitor"));
        assert!(is_virtual_display_strings("MttVDD", ""));
        assert!(!is_virtual_display_strings("AMD Radeon RX 6600 XT", "Generic PnP Monitor"));
        assert!(!is_virtual_display_strings("KG241Q S", r"\\?\DISPLAY#ACR074D#7"));
        assert!(!is_virtual_display_strings("NVIDIA GeForce RTX 4070", "DELL U2723QE"));
    }
}
