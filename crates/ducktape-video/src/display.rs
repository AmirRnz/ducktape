use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplayMonitors,
    EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::core::{BOOL, PCWSTR};

const MONITORINFOF_PRIMARY_U32: u32 = 1;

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

/// Select the best secondary display for off-screen window parking.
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
        assert!(is_virtual_display_strings("Parsec Virtual Display Adapter", "Generic PnP Monitor"));
        assert!(is_virtual_display_strings("IddSampleDriver Device", "Generic Non-PnP Monitor"));
        assert!(is_virtual_display_strings("MttVDD", ""));
        assert!(!is_virtual_display_strings("AMD Radeon RX 6600 XT", "Generic PnP Monitor"));
        assert!(!is_virtual_display_strings("NVIDIA GeForce RTX 4070", "DELL U2723QE"));
    }
}
