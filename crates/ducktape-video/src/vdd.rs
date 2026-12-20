use std::io::Write;
use std::ptr::null_mut;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::core::BOOL;
use windows::Win32::Graphics::Gdi::{
    DISPLAY_DEVICEW, DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplayMonitors,
    EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::core::PCWSTR;

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub index: usize,
    pub device_name: String,
    pub device_string: String,
    pub rect: RECT,
    pub width: i32,
    pub height: i32,
    pub refresh_hz: u32,
    pub is_primary: bool,
    pub is_virtual_candidate: bool,
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn looks_virtual(device_string: &str) -> bool {
    let s = device_string.to_ascii_lowercase();
    s.contains("virtual")
        || s.contains("idd")
        || s.contains("vdd")
        || s.contains("mtt")
        || s.contains("parsec")
        || s.contains("sudovda")
        || s.contains("amyuni")
        || s.contains("spacedesk")
        || s.contains("mumu")
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let mut list: Vec<MonitorInfo> = Vec::new();
    unsafe extern "system" fn enum_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<MonitorInfo>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(hmon, &mut mi.monitorInfo) }.as_bool() {
            let dev_name = utf16_z_to_string(&mi.szDevice);
            let mut dd = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            let _ = unsafe { EnumDisplayDevicesW(PCWSTR(mi.szDevice.as_ptr()), 0, &mut dd, 0) };
            let dev_str = utf16_z_to_string(&dd.DeviceString);
            let mut dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let hz = if unsafe {
                EnumDisplaySettingsW(
                    PCWSTR(mi.szDevice.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut dm,
                )
            }
            .as_bool()
            {
                dm.dmDisplayFrequency.max(60)
            } else {
                60
            };
            let r = mi.monitorInfo.rcMonitor;
            let is_primary = (mi.monitorInfo.dwFlags & 1) != 0;
            list.push(MonitorInfo {
                index: list.len(),
                device_name: dev_name,
                device_string: dev_str.clone(),
                rect: r,
                width: r.right - r.left,
                height: r.bottom - r.top,
                refresh_hz: hz,
                is_primary,
                is_virtual_candidate: !is_primary && looks_virtual(&dev_str),
            });
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM((&mut list as *mut Vec<MonitorInfo>) as isize),
        );
    }
    list
}

pub fn pick_primary_and_virtual(
    preferred_device: Option<&str>,
) -> (Option<MonitorInfo>, Option<MonitorInfo>) {
    let mons = enumerate_monitors();
    let primary = mons
        .iter()
        .find(|m| m.is_primary)
        .cloned()
        .or_else(|| mons.first().cloned());

    let virtual_mon = if let Some(pref) = preferred_device.filter(|s| !s.is_empty()) {
        mons.iter()
            .find(|m| m.device_name.eq_ignore_ascii_case(pref))
            .cloned()
    } else {
        mons.iter()
            .find(|m| m.is_virtual_candidate)
            .cloned()
            .or_else(|| mons.iter().find(|m| !m.is_primary).cloned())
    };
    (primary, virtual_mon)
}

/// Send control command to VirtualDrivers/Virtual-Display-Driver (MttVDD) if installed.
pub fn send_mtt_vdd_command(cmd: &str) -> Result<(), String> {
    let path: Vec<u16> = r"\\.\pipe\MTTVirtualDisplayPipe\0".encode_utf16().collect();
    unsafe {
        let h = CreateFileW(
            PCWSTR(path.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
        .map_err(|e| format!("MttVDD pipe not open: {e}"))?;

        let mut written = 0u32;
        let bytes = cmd.as_bytes();
        let ok = windows::Win32::Storage::FileSystem::WriteFile(
            h,
            Some(bytes),
            Some(&mut written),
            Some(null_mut()),
        );
        let _ = windows::Win32::Foundation::CloseHandle(h);
        ok.map_err(|e| format!("MttVDD WriteFile failed: {e}"))?;
        let _ = std::io::stdout().flush();
        Ok(())
    }
}

pub fn is_mtt_vdd_pipe_available() -> bool {
    let path: Vec<u16> = r"\\.\pipe\MTTVirtualDisplayPipe\0".encode_utf16().collect();
    unsafe {
        if let Ok(h) = CreateFileW(
            PCWSTR(path.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        ) {
            let _ = windows::Win32::Foundation::CloseHandle(h);
            true
        } else {
            false
        }
    }
}
