use std::collections::HashMap;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::null_mut;
use std::time::{Duration, Instant};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DICD_GENERATE_ID, DIF_REGISTERDEVICE, DIF_REMOVE, GUID_DEVCLASS_DISPLAY, HDEVINFO,
    INSTALLFLAG_FORCE, SP_DEVINFO_DATA, SPDRP_HARDWAREID, SetupDiCallClassInstaller,
    SetupDiCreateDeviceInfoList, SetupDiCreateDeviceInfoW, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW,
    SetupDiSetDeviceRegistryPropertyW, UpdateDriverForPlugAndPlayDevicesW,
};
use windows::Win32::Foundation::{LPARAM, POINTL, RECT};
use windows::Win32::Graphics::Gdi::{
    CDS_NORESET, CDS_TYPE, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW,
    DISP_CHANGE_SUCCESSFUL, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICEW, DM_BITSPERPEL,
    DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, ENUM_CURRENT_SETTINGS,
    ENUM_DISPLAY_SETTINGS_MODE, EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW,
    GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, KEY_WRITE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegSetValueExW,
};
use windows::core::{BOOL, PCWSTR};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const VDD_SETTINGS_DIR: &str = r"C:\VirtualDisplayDriver";

const DEFAULT_VDD_SETTINGS_XML: &str = r#"<?xml version='1.0' encoding='utf-8'?>
<vdd_settings>
  <monitors>
    <count>1</count>
  </monitors>
  <gpu>
    <friendlyname>default</friendlyname>
  </gpu>
  <global>
    <g_refresh_rate>60</g_refresh_rate>
  </global>
  <resolutions>
    <resolution><width>1920</width><height>1080</height><refresh_rate>60</refresh_rate></resolution>
    <resolution><width>1366</width><height>768</height><refresh_rate>60</refresh_rate></resolution>
    <resolution><width>1600</width><height>900</height><refresh_rate>60</refresh_rate></resolution>
    <resolution><width>1440</width><height>900</height><refresh_rate>60</refresh_rate></resolution>
    <resolution><width>1280</width><height>720</height><refresh_rate>60</refresh_rate></resolution>
    <resolution><width>1024</width><height>768</height><refresh_rate>60</refresh_rate></resolution>
    <resolution><width>2560</width><height>1440</height><refresh_rate>60</refresh_rate></resolution>
    <resolution><width>3840</width><height>2160</height><refresh_rate>60</refresh_rate></resolution>
  </resolutions>
  <logging>
    <SendLogsThroughPipe>true</SendLogsThroughPipe>
    <logging>false</logging>
    <debuglogging>false</debuglogging>
  </logging>
  <colour>
    <SDR10bit>false</SDR10bit>
    <HDRPlus>false</HDRPlus>
    <ColourFormat>RGB</ColourFormat>
  </colour>
  <cursor>
    <HardwareCursor>true</HardwareCursor>
    <CursorMaxX>128</CursorMaxX>
    <CursorMaxY>128</CursorMaxY>
    <AlphaCursorSupport>true</AlphaCursorSupport>
  </cursor>
  <iddcx>
    <D3D12SwapChain>true</D3D12SwapChain>
    <VirtualI2c>false</VirtualI2c>
    <StaticDesktopReencodeFrameCount>0</StaticDesktopReencodeFrameCount>
  </iddcx>
</vdd_settings>
"#;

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

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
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
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    // Map GDI display adapter names (e.g. \\.\DISPLAY5 -> "Virtual Display Driver") first
    // because querying EnumDisplayDevicesW on a specific display yields the monitor model ("Generic PnP Monitor").
    let mut adapter_map: HashMap<String, String> = HashMap::new();
    let mut idx = 0u32;
    loop {
        let mut ad = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), idx, &mut ad, 0) }.as_bool() {
            break;
        }
        let dname = utf16_z_to_string(&ad.DeviceName);
        let dstr = utf16_z_to_string(&ad.DeviceString);
        if !dname.is_empty() && !dstr.is_empty() {
            adapter_map.insert(dname.to_ascii_uppercase(), dstr);
        }
        idx += 1;
    }

    struct EnumCtx<'a> {
        adapter_map: &'a HashMap<String, String>,
        list: Vec<MonitorInfo>,
    }
    let mut ctx = EnumCtx {
        adapter_map: &adapter_map,
        list: Vec::new(),
    };

    unsafe extern "system" fn enum_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let ctx = unsafe { &mut *(data.0 as *mut EnumCtx<'_>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(hmon, &mut mi.monitorInfo) }.as_bool() {
            let dev_name = utf16_z_to_string(&mi.szDevice);
            let adapter_str = ctx
                .adapter_map
                .get(&dev_name.to_ascii_uppercase())
                .cloned()
                .unwrap_or_default();

            let mut dd = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            let _ = unsafe { EnumDisplayDevicesW(PCWSTR(mi.szDevice.as_ptr()), 0, &mut dd, 0) };
            let mon_str = utf16_z_to_string(&dd.DeviceString);
            let dev_str = if !adapter_str.is_empty() {
                adapter_str.clone()
            } else {
                mon_str.clone()
            };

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
            let is_virtual = !is_primary && (looks_virtual(&adapter_str) || looks_virtual(&mon_str));
            ctx.list.push(MonitorInfo {
                index: ctx.list.len(),
                device_name: dev_name,
                device_string: dev_str,
                rect: r,
                width: r.right - r.left,
                height: r.bottom - r.top,
                refresh_hz: hz,
                is_primary,
                is_virtual_candidate: is_virtual,
            });
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM((&mut ctx as *mut EnumCtx<'_>) as isize),
        );
    }
    ctx.list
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

/// Ensure a Virtual Display Driver adapter (e.g. MttVDD) is attached to the Windows desktop
/// and configured to match the client's native resolution `(target_w x target_h)`.
pub fn ensure_vdd_ready_for_resolution(
    target_w: u16,
    target_h: u16,
    primary_rect: RECT,
) -> Option<MonitorInfo> {
    let tw = u32::from(target_w.max(640));
    let th = u32::from(target_h.max(480));

    let mut vdd_dev_name: Option<String> = None;
    let mut attached = false;
    let mut idx = 0u32;
    loop {
        let mut dd = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), idx, &mut dd, 0) }.as_bool() {
            break;
        }
        let dname = utf16_z_to_string(&dd.DeviceName);
        let dstr = utf16_z_to_string(&dd.DeviceString);
        if !dname.is_empty() && looks_virtual(&dstr) {
            let is_att = (dd.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0) != 0;
            if is_att || vdd_dev_name.is_none() {
                vdd_dev_name = Some(dname);
                attached = is_att;
                if is_att {
                    break;
                }
            }
        }
        idx += 1;
    }

    let dev_name = vdd_dev_name?;
    let w_dev = wide(&dev_name);

    if attached {
        let mut cur = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if unsafe {
            EnumDisplaySettingsW(PCWSTR(w_dev.as_ptr()), ENUM_CURRENT_SETTINGS, &mut cur)
        }
        .as_bool()
            && cur.dmPelsWidth == tw
            && cur.dmPelsHeight == th
        {
            return pick_primary_and_virtual(Some(&dev_name)).1;
        }
    }

    // Enumerate supported 32-bpp modes to choose exact `(tw, th)` or best <= target fit.
    let mut exact_dm: Option<DEVMODEW> = None;
    let mut fallback_dm: Option<(i64, DEVMODEW)> = None;
    let mut mode_idx = 0u32;
    loop {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !unsafe {
            EnumDisplaySettingsW(
                PCWSTR(w_dev.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(mode_idx),
                &mut dm,
            )
        }
        .as_bool()
        {
            break;
        }
        mode_idx += 1;
        if dm.dmBitsPerPel != 32 {
            continue;
        }
        let hz_pref = i64::from(dm.dmDisplayFrequency == 60);
        if dm.dmPelsWidth == tw && dm.dmPelsHeight == th {
            if exact_dm
                .as_ref()
                .is_none_or(|e| e.dmDisplayFrequency != 60 && dm.dmDisplayFrequency == 60)
            {
                exact_dm = Some(dm);
            }
            if dm.dmDisplayFrequency == 60 {
                break;
            }
        } else if dm.dmPelsWidth <= tw && dm.dmPelsHeight <= th {
            let score = i64::from(dm.dmPelsWidth) * i64::from(dm.dmPelsHeight) * 2 + hz_pref;
            if fallback_dm.as_ref().is_none_or(|(bs, _)| score > *bs) {
                fallback_dm = Some((score, dm));
            }
        }
    }

    let mut chosen = exact_dm
        .or_else(|| fallback_dm.map(|(_, dm)| dm))
        .unwrap_or_else(|| {
            let mut dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            unsafe {
                let _ = EnumDisplaySettingsW(
                    PCWSTR(w_dev.as_ptr()),
                    ENUM_DISPLAY_SETTINGS_MODE(0),
                    &mut dm,
                );
            }
            dm
        });

    if chosen.dmPelsWidth == 0 || chosen.dmPelsHeight == 0 {
        return pick_primary_and_virtual(Some(&dev_name)).1;
    }

    chosen.Anonymous1.Anonymous2.dmPosition = POINTL {
        x: primary_rect.right,
        y: primary_rect.top,
    };
    chosen.dmFields |=
        DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY;

    let res = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(w_dev.as_ptr()),
            Some(&chosen),
            None,
            CDS_UPDATEREGISTRY | CDS_NORESET,
            None,
        )
    };
    if res == DISP_CHANGE_SUCCESSFUL {
        unsafe {
            let _ = ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None);
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    pick_primary_and_virtual(Some(&dev_name))
        .1
        .or_else(|| pick_primary_and_virtual(None).1)
}

fn find_inf_recursive(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("MttVDD.inf");
    if direct.exists() {
        return Some(direct);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir()
            && let Some(found) = find_inf_recursive(&p)
        {
            return Some(found);
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("inf"))
        {
            return Some(p);
        }
    }
    None
}

fn download_mtt_vdd(vdd_dir: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(vdd_dir).map_err(|e| format!("create vdd dir: {e}"))?;
    let ps_cmd = format!(
        "$ErrorActionPreference='Stop'; \
         $rel=Invoke-RestMethod -Uri 'https://api.github.com/repos/VirtualDrivers/Virtual-Display-Driver/releases/latest' -Headers @{{'User-Agent'='DuckTape'}}; \
         $asset=$rel.assets | Where-Object {{ $_.name -match 'x64.*Driver.*\\.zip$' }} | Select-Object -First 1; \
         if (-not $asset) {{ $asset=$rel.assets | Where-Object {{ $_.name -match 'x64.*\\.zip$' }} | Select-Object -First 1 }}; \
         $zip=Join-Path $env:TEMP 'DuckTape_MttVDD.zip'; \
         Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $zip; \
         Expand-Archive -Path $zip -DestinationPath '{}' -Force; \
         Remove-Item $zip -Force -ErrorAction SilentlyContinue",
        vdd_dir.display()
    );
    let out = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps_cmd])
        .output()
        .map_err(|e| format!("download VDD: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("Failed to download Virtual Display Driver: {err}"));
    }
    find_inf_recursive(vdd_dir).ok_or_else(|| "No MttVDD.inf found after download".into())
}

fn write_vdd_config_and_registry() -> Result<(), String> {
    let settings_dir = Path::new(VDD_SETTINGS_DIR);
    fs::create_dir_all(settings_dir).map_err(|e| format!("create C:\\VirtualDisplayDriver: {e}"))?;
    let xml_path = settings_dir.join("vdd_settings.xml");
    if !xml_path.exists() {
        fs::write(&xml_path, DEFAULT_VDD_SETTINGS_XML)
            .map_err(|e| format!("write vdd_settings.xml: {e}"))?;
    }

    let subkey = wide(r"SOFTWARE\MikeTheTech\VirtualDisplayDriver");
    unsafe {
        let mut hk = Default::default();
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            None,
            Default::default(),
            KEY_WRITE,
            None,
            &mut hk,
            None,
        )
        .ok()
        .map_err(|e| format!("RegCreateKeyExW MttVDD: {e}"))?;
        let wn = wide("vddpath");
        let wv = wide(VDD_SETTINGS_DIR);
        let bytes = std::slice::from_raw_parts(wv.as_ptr().cast::<u8>(), wv.len() * 2);
        let res = RegSetValueExW(hk, PCWSTR(wn.as_ptr()), Some(0), REG_SZ, Some(bytes));
        let _ = RegCloseKey(hk);
        res.ok().map_err(|e| format!("RegSetValueExW vddpath: {e}"))?;
    }
    Ok(())
}

fn has_mtt_vdd_device() -> bool {
    unsafe {
        let Ok(hdev) = SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_DISPLAY),
            PCWSTR::null(),
            None,
            Default::default(),
        ) else {
            return false;
        };
        let mut idx = 0u32;
        let mut dev_data = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let mut found = false;
        let mut buf = [0u8; 512];
        while SetupDiEnumDeviceInfo(hdev, idx, &mut dev_data).is_ok() {
            idx += 1;
            let mut req = 0u32;
            if SetupDiGetDeviceRegistryPropertyW(
                hdev,
                &dev_data,
                SPDRP_HARDWAREID,
                None,
                Some(&mut buf),
                Some(&mut req),
            )
            .is_ok()
            {
                let u16s = std::slice::from_raw_parts(
                    buf.as_ptr().cast::<u16>(),
                    (req as usize).min(buf.len()) / 2,
                );
                let hwids = String::from_utf16_lossy(u16s).to_ascii_lowercase();
                if hwids.contains("mttvdd") {
                    found = true;
                    break;
                }
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(hdev);
        found
    }
}

fn create_mtt_vdd_root_device() -> Result<(), String> {
    unsafe {
        let hdev: HDEVINFO = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_DISPLAY), None)
            .map_err(|e| format!("SetupDiCreateDeviceInfoList: {e}"))?;
        let mut dev_data = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // DICD_GENERATE_ID requires a bare device name without backslashes (`ROOT\...` fails with 0xE0000205).
        let dev_name = wide("MttVDD");
        let dev_desc = wide("DuckTape Virtual Display Driver");
        if let Err(e) = SetupDiCreateDeviceInfoW(
            hdev,
            PCWSTR(dev_name.as_ptr()),
            &GUID_DEVCLASS_DISPLAY,
            PCWSTR(dev_desc.as_ptr()),
            None,
            DICD_GENERATE_ID,
            Some(&mut dev_data),
        ) {
            let _ = SetupDiDestroyDeviceInfoList(hdev);
            return Err(format!("SetupDiCreateDeviceInfoW: {e}"));
        }

        // SPDRP_HARDWAREID expects a REG_MULTI_SZ double-null-terminated UTF-16 buffer.
        let mut hwid_u16: Vec<u16> = r"Root\MttVDD".encode_utf16().collect();
        hwid_u16.push(0);
        hwid_u16.push(0);
        let hwid_bytes =
            std::slice::from_raw_parts(hwid_u16.as_ptr().cast::<u8>(), hwid_u16.len() * 2);

        if let Err(e) = SetupDiSetDeviceRegistryPropertyW(
            hdev,
            &mut dev_data,
            SPDRP_HARDWAREID,
            Some(hwid_bytes),
        ) {
            let _ = SetupDiDestroyDeviceInfoList(hdev);
            return Err(format!("SetupDiSetDeviceRegistryPropertyW: {e}"));
        }

        let reg_res = SetupDiCallClassInstaller(DIF_REGISTERDEVICE, hdev, Some(&dev_data));
        let _ = SetupDiDestroyDeviceInfoList(hdev);
        reg_res.map_err(|e| format!("DIF_REGISTERDEVICE: {e}"))?;
        Ok(())
    }
}

/// Install the signed MttVDD Virtual Display Driver and instantiate the `Root\MttVDD` display device.
/// Must be called from an elevated process.
pub fn install_mtt_vdd(vdd_dir: &Path) -> Result<String, String> {
    let inf_path = match find_inf_recursive(vdd_dir) {
        Some(p) => p,
        None => download_mtt_vdd(vdd_dir)?,
    };

    write_vdd_config_and_registry()?;

    // Stage into Windows Driver Store first so UpdateDriverForPlugAndPlayDevicesW binds cleanly.
    let _ = Command::new("pnputil.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/add-driver", &inf_path.to_string_lossy(), "/install"])
        .output();

    if !has_mtt_vdd_device() {
        create_mtt_vdd_root_device()?;
    }

    let hwid = wide(r"Root\MttVDD");
    let inf_w = wide(&inf_path.to_string_lossy());
    let mut reboot = BOOL(0);
    unsafe {
        UpdateDriverForPlugAndPlayDevicesW(
            None,
            PCWSTR(hwid.as_ptr()),
            PCWSTR(inf_w.as_ptr()),
            INSTALLFLAG_FORCE,
            Some(&mut reboot),
        )
        .map_err(|e| format!("UpdateDriverForPlugAndPlayDevicesW: {e}"))?;
    }

    // Poll up to 4 seconds for Windows Display Enumeration to surface the virtual monitor.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        let (_, vmon) = pick_primary_and_virtual(None);
        if let Some(m) = vmon {
            return Ok(format!(
                "Virtual display active: {} ({}x{})",
                m.device_string, m.width, m.height
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    Ok("Virtual Display Driver installed (Root\\MttVDD created).".into())
}

/// Remove any `Root\MttVDD` display device nodes from Device Manager.
/// Must be called from an elevated process.
pub fn uninstall_mtt_vdd() -> Result<String, String> {
    let mut removed = 0u32;
    unsafe {
        let hdev = SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_DISPLAY),
            PCWSTR::null(),
            None,
            Default::default(),
        )
        .map_err(|e| format!("SetupDiGetClassDevsW: {e}"))?;
        let mut idx = 0u32;
        let mut dev_data = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let mut buf = [0u8; 512];
        while SetupDiEnumDeviceInfo(hdev, idx, &mut dev_data).is_ok() {
            idx += 1;
            let mut req = 0u32;
            if SetupDiGetDeviceRegistryPropertyW(
                hdev,
                &dev_data,
                SPDRP_HARDWAREID,
                None,
                Some(&mut buf),
                Some(&mut req),
            )
            .is_ok()
            {
                let u16s = std::slice::from_raw_parts(
                    buf.as_ptr().cast::<u16>(),
                    (req as usize).min(buf.len()) / 2,
                );
                let hwids = String::from_utf16_lossy(u16s).to_ascii_lowercase();
                if hwids.contains("mttvdd")
                    && SetupDiCallClassInstaller(DIF_REMOVE, hdev, Some(&dev_data)).is_ok()
                {
                    removed += 1;
                }
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(hdev);
    }
    Ok(format!("Removed {removed} MttVDD virtual display device(s)."))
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
