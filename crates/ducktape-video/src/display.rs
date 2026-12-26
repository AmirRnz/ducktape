use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW,
    GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::core::{BOOL, PCWSTR};

const MONITORINFOF_PRIMARY_U32: u32 = 1;

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub device_name: String,
    pub rect: RECT,
    pub work_rect: RECT,
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u32,
    pub is_primary: bool,
}

/// Enumerate attached physical displays cleanly without virtual display drivers.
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
            let name_len = mi
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(mi.szDevice.len());
            let device_name = String::from_utf16_lossy(&mi.szDevice[..name_len]);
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
                rect: r,
                work_rect: mi.monitorInfo.rcWork,
                width: w,
                height: h,
                refresh_hz,
                is_primary: (mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY_U32) != 0,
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
