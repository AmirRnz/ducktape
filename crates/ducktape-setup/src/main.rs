#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ducktape_video::display::detach_virtual_display;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::env;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DICD_GENERATE_ID, DIF_REGISTERDEVICE, DIF_REMOVE, DIGCF_PRESENT, SP_DEVINFO_DATA, SPDRP_HARDWAREID,
    SetupDiCallClassInstaller, SetupDiCreateDeviceInfoList, SetupDiCreateDeviceInfoW,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceRegistryPropertyW, SetupDiSetDeviceRegistryPropertyW,
};
use windows::Win32::Foundation::{FreeLibrary, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget,
    ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CreateCompatibleDC, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, EndPaint, GetDIBits, GetObjectW, InvalidateRect, PAINTSTRUCT,
    ScreenToClient, ValidateRect,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, KEY_WRITE, REG_DWORD, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW,
    RegSetValueExW,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetIconInfo, GetMessageW, HCURSOR, HICON, ICONINFO, IDC_ARROW, IDC_HAND, IMAGE_ICON,
    LR_SHARED, LoadCursorW, LoadImageW, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION,
    MB_ICONWARNING, MB_OK, MB_YESNO, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW,
    SPI_GETWORKAREA, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY, WM_DPICHANGED,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_SIZE,
    WNDCLASSW, WS_CAPTION, WS_CLIPCHILDREN, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};
use windows::core::{BOOL, GUID, Interface, PCSTR, PCWSTR};
use windows_numerics::Vector2;

fn pt2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

static PAYLOAD_LZ4: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ducktape.exe.lz4"));
static VDD_BUNDLE_LZ4: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vdd_bundle.lz4"));
static LICENSE_TXT: &[u8] = include_bytes!("../../../LICENSE");
static THIRD_PARTY_LICENSES_TXT: &[u8] = include_bytes!("../../../THIRD_PARTY_LICENSES.md");
static OPTIMIZE_WIFI_PS1: &[u8] = include_bytes!("../../../scripts/optimize-wifi.ps1");

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WM_INSTALL_STATUS: u32 = WM_APP + 101;
const WM_INSTALL_DONE: u32 = WM_APP + 102;
const WM_SMOKE_QUIT: u32 = WM_APP + 103;

const LOGICAL_W: f32 = 540.0;
const LOGICAL_H: f32 = 510.0;

const HIT_ROLE_SERVER: u32 = 1;
const HIT_ROLE_CLIENT: u32 = 2;
const HIT_CHK_FIREWALL: u32 = 3;
const HIT_CHK_AUTOSTART: u32 = 4;
const HIT_CHK_SHORTCUTS: u32 = 5;
const HIT_CHK_VDD: u32 = 6;
const HIT_CHK_WIFI: u32 = 7;
const HIT_BTN_UNINSTALL: u32 = 8;
const HIT_BTN_CANCEL: u32 = 9;
const HIT_BTN_INSTALL: u32 = 10;

const DISPLAY_CLASS_GUID: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);
const VDD_DIR_PATH: &str = r"C:\VirtualDisplayDriver";
const VDD_HWID: &str = r"Root\MttVDD";
const VDD_MANAGED_FLAG: &str = "vdd_managed.flag";

#[derive(Clone, Copy)]
struct HitZone {
    id: u32,
    rect: D2D_RECT_F,
}

#[derive(Clone)]
struct InstallConfig {
    install_dir: PathBuf,
    is_server: bool,
    install_vdd: bool,
    firewall: bool,
    autostart: bool,
    shortcuts: bool,
    optimize_wifi: bool,
    write_registry: bool,
    copy_uninstaller: bool,
    launch_after: bool,
    silent_launch: bool,
    stop_running: bool,
}

impl InstallConfig {
    fn interactive_default() -> Self {
        Self {
            install_dir: default_install_dir(),
            is_server: true,
            install_vdd: true,
            firewall: true,
            autostart: true,
            shortcuts: true,
            optimize_wifi: false,
            write_registry: true,
            copy_uninstaller: true,
            launch_after: true,
            silent_launch: false,
            stop_running: true,
        }
    }
}

struct InstallReport {
    install_dir: PathBuf,
    warnings: Vec<String>,
}

enum SetupAction {
    StartInstall(InstallConfig),
    Uninstall,
    CloseWindow,
}

struct SetupUiState {
    hwnd: HWND,
    icon_big: HICON,
    dpi: u32,
    scale: f32,
    already_installed: bool,
    is_server: bool,
    opt_vdd: bool,
    opt_firewall: bool,
    opt_autostart: bool,
    opt_shortcuts: bool,
    opt_wifi: bool,
    installing: bool,
    progress_pct: u8,
    status_text: String,
    hover_id: Option<u32>,
    tracking_leave: bool,
    hits: Vec<HitZone>,
    d2d_factory: ID2D1Factory,
    _dw_factory: IDWriteFactory,
    rt: Option<ID2D1HwndRenderTarget>,
    icon_bmp: Option<ID2D1Bitmap>,
    font_title: IDWriteTextFormat,
    font_h2: IDWriteTextFormat,
    font_body: IDWriteTextFormat,
    font_small: IDWriteTextFormat,
    font_btn: IDWriteTextFormat,
}

static STATUS_QUEUE: Mutex<Option<(u8, String)>> = Mutex::new(None);
static DONE_RESULT: Mutex<Option<Result<InstallReport, String>>> = Mutex::new(None);

thread_local! {
    static SETUP_UI: RefCell<Option<SetupUiState>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn color(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a,
    }
}

fn rrect(l: f32, t: f32, r: f32, b: f32, rad: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: l,
            top: t,
            right: r,
            bottom: b,
        },
        radiusX: rad,
        radiusY: rad,
    }
}

fn pt_in(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

fn default_install_dir() -> PathBuf {
    let pf = env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    pf.join("DuckTape")
}

fn decompress_payload() -> Result<Vec<u8>, String> {
    if PAYLOAD_LZ4.is_empty() {
        return Err("Installer payload is empty (build ducktape-app release first).".into());
    }
    let raw = lz4_flex::decompress_size_prepended(PAYLOAD_LZ4)
        .map_err(|e| format!("Failed to decompress DuckTape payload: {e}"))?;
    if raw.len() < 1024 || &raw[0..2] != b"MZ" {
        return Err("Embedded payload is not a valid Windows executable.".into());
    }
    Ok(raw)
}

fn stop_running_ducktape(dir: &Path) {
    let exe = dir.join("ducktape.exe");
    if exe.exists() {
        let _ = Command::new(&exe)
            .creation_flags(CREATE_NO_WINDOW)
            .arg("--quit")
            .output();
        std::thread::sleep(std::time::Duration::from_millis(350));
    }
    let _ = Command::new("taskkill.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/F", "/IM", "ducktape.exe"])
        .output();
    std::thread::sleep(std::time::Duration::from_millis(150));
}

fn write_with_retry(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut last_err = None;
    for attempt in 0..5 {
        match fs::write(path, data) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
    }
    Err(format!(
        "Failed to write {}: {}",
        path.display(),
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

fn create_shortcut(lnk_path: &Path, target_exe: &Path, desc: &str) -> Result<(), String> {
    if let Some(parent) = lnk_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("ShellLink COM: {e}"))?;
        link.SetPath(PCWSTR(wide(&target_exe.to_string_lossy()).as_ptr()))
            .map_err(|e| format!("SetPath: {e}"))?;
        if let Some(wd) = target_exe.parent() {
            link.SetWorkingDirectory(PCWSTR(wide(&wd.to_string_lossy()).as_ptr()))
                .map_err(|e| format!("SetWorkingDirectory: {e}"))?;
        }
        link.SetDescription(PCWSTR(wide(desc).as_ptr()))
            .map_err(|e| format!("SetDescription: {e}"))?;
        link.SetIconLocation(PCWSTR(wide(&target_exe.to_string_lossy()).as_ptr()), 0)
            .map_err(|e| format!("SetIconLocation: {e}"))?;
        let pf: IPersistFile = link.cast().map_err(|e| format!("IPersistFile: {e}"))?;
        pf.Save(PCWSTR(wide(&lnk_path.to_string_lossy()).as_ptr()), true)
            .map_err(|e| format!("Save shortcut: {e}"))?;
    }
    Ok(())
}

fn write_uninstall_registry(
    dir: &Path,
    exe: &Path,
    uninst_exe: &Path,
    kb_size: u32,
) -> Result<(), String> {
    let subkey = wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\DuckTape");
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
        .map_err(|e| format!("RegCreateKeyExW: {e}"))?;

        let set_sz = |name: &str, val: &str| {
            let wn = wide(name);
            let wv = wide(val);
            let bytes = std::slice::from_raw_parts(wv.as_ptr().cast::<u8>(), wv.len() * 2);
            let _ = RegSetValueExW(hk, PCWSTR(wn.as_ptr()), Some(0), REG_SZ, Some(bytes));
        };
        let set_dw = |name: &str, val: u32| {
            let wn = wide(name);
            let bytes = val.to_le_bytes();
            let _ = RegSetValueExW(hk, PCWSTR(wn.as_ptr()), Some(0), REG_DWORD, Some(&bytes));
        };

        set_sz("DisplayName", "DuckTape (Software KVM & App Window Sharing)");
        set_sz("DisplayVersion", "0.6.0");
        set_sz("Publisher", "AmirRnz");
        set_sz("URLInfoAbout", "https://github.com/AmirRnz/ducktape");
        set_sz("DisplayIcon", &exe.to_string_lossy());
        set_sz("InstallLocation", &dir.to_string_lossy());
        set_sz(
            "UninstallString",
            &format!("\"{}\" --uninstall", uninst_exe.to_string_lossy()),
        );
        set_dw("EstimatedSize", kb_size);
        set_dw("NoModify", 1);
        set_dw("NoRepair", 1);

        let _ = RegCloseKey(hk);
    }
    Ok(())
}

fn unpack_vdd_bundle(lz4_bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if lz4_bytes.is_empty() {
        return Err("Virtual Display Driver bundle not embedded in this build".into());
    }
    let raw = lz4_flex::decompress_size_prepended(lz4_bytes)
        .map_err(|e| format!("Decompress VDD bundle: {e}"))?;
    if raw.len() < 4 {
        return Err("Corrupt VDD bundle header".into());
    }
    let count = u32::from_le_bytes(raw[0..4].try_into().unwrap()) as usize;
    let mut off = 4usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if off + 2 > raw.len() {
            return Err("Truncated VDD filename length".into());
        }
        let nlen = u16::from_le_bytes(raw[off..off + 2].try_into().unwrap()) as usize;
        off += 2;
        if off + nlen + 4 > raw.len() {
            return Err("Truncated VDD entry header".into());
        }
        let name = std::str::from_utf8(&raw[off..off + nlen])
            .map_err(|_| "Invalid UTF-8 in VDD bundle")?
            .to_string();
        off += nlen;
        let dlen = u32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as usize;
        off += 4;
        if off + dlen > raw.len() {
            return Err("Truncated VDD file payload".into());
        }
        out.push((name, raw[off..off + dlen].to_vec()));
        off += dlen;
    }
    Ok(out)
}

fn call_update_driver_for_pnp(hwid: &str, inf_path: &Path) -> Result<(), String> {
    type UpdateDriverFn = unsafe extern "system" fn(
        hwnd_parent: HWND,
        hardware_id: PCWSTR,
        full_inf_path: PCWSTR,
        install_flags: u32,
        reboot_required: *mut BOOL,
    ) -> BOOL;

    let dll_w = wide("newdev.dll");
    let hmod = unsafe { LoadLibraryW(PCWSTR(dll_w.as_ptr())) }
        .map_err(|e| format!("LoadLibraryW(newdev.dll): {e}"))?;
    let proc = unsafe {
        GetProcAddress(
            hmod,
            PCSTR(c"UpdateDriverForPlugAndPlayDevicesW".as_ptr().cast()),
        )
    };
    let res = if let Some(p) = proc {
        let func: UpdateDriverFn = unsafe { std::mem::transmute(p) };
        let hwid_w = wide(hwid);
        let inf_w = wide(&inf_path.to_string_lossy());
        let mut reboot = BOOL(0);
        let ok = unsafe {
            func(
                HWND::default(),
                PCWSTR(hwid_w.as_ptr()),
                PCWSTR(inf_w.as_ptr()),
                1, // INSTALLFLAG_FORCE
                &mut reboot,
            )
        };
        if ok.as_bool() {
            Ok(())
        } else {
            Err(format!(
                "UpdateDriverForPlugAndPlayDevicesW failed ({})",
                std::io::Error::last_os_error()
            ))
        }
    } else {
        Err("UpdateDriverForPlugAndPlayDevicesW export not found".into())
    };
    unsafe {
        let _ = FreeLibrary(hmod);
    }
    res
}

fn has_mttvdd_device() -> bool {
    let Ok(hset) = (unsafe {
        SetupDiGetClassDevsW(Some(&DISPLAY_CLASS_GUID), PCWSTR::null(), None, DIGCF_PRESENT)
    }) else {
        return false;
    };
    let mut found = false;
    let mut idx = 0u32;
    let mut buf = vec![0u8; 512];
    loop {
        let mut dev = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInfo(hset, idx, &mut dev) }.is_err() {
            break;
        }
        let mut req = 0u32;
        if unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                hset,
                &dev,
                SPDRP_HARDWAREID,
                None,
                Some(&mut buf),
                Some(&mut req),
            )
        }
        .is_ok()
        {
            let words = (req as usize / 2).min(buf.len() / 2);
            let mut u16s = Vec::with_capacity(words);
            for chunk in buf[..words * 2].as_chunks::<2>().0 {
                u16s.push(u16::from_le_bytes([chunk[0], chunk[1]]));
            }
            let txt = String::from_utf16_lossy(&u16s).to_ascii_lowercase();
            if txt.contains("mttvdd") {
                found = true;
                break;
            }
        }
        idx += 1;
    }
    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(hset);
    }
    found
}

fn create_mttvdd_root_device() -> Result<(), String> {
    let hset = unsafe { SetupDiCreateDeviceInfoList(Some(&DISPLAY_CLASS_GUID), None) }
        .map_err(|e| format!("SetupDiCreateDeviceInfoList: {e}"))?;
    let res = (|| -> Result<(), String> {
        let mut dev = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let cls_w = wide("Display");
        let desc_w = wide("Virtual Display Driver");
        unsafe {
            SetupDiCreateDeviceInfoW(
                hset,
                PCWSTR(cls_w.as_ptr()),
                &DISPLAY_CLASS_GUID,
                PCWSTR(desc_w.as_ptr()),
                None,
                DICD_GENERATE_ID,
                Some(&mut dev),
            )
        }
        .map_err(|e| format!("SetupDiCreateDeviceInfoW: {e}"))?;

        let mut hwid_u16: Vec<u16> = VDD_HWID.encode_utf16().collect();
        hwid_u16.push(0);
        hwid_u16.push(0);
        let hwid_bytes: Vec<u8> = hwid_u16.iter().flat_map(|w| w.to_le_bytes()).collect();
        unsafe {
            SetupDiSetDeviceRegistryPropertyW(
                hset,
                &mut dev,
                SPDRP_HARDWAREID,
                Some(&hwid_bytes),
            )
        }
        .map_err(|e| format!("SetupDiSetDeviceRegistryPropertyW: {e}"))?;

        unsafe { SetupDiCallClassInstaller(DIF_REGISTERDEVICE, hset, Some(&dev)) }
            .map_err(|e| format!("SetupDiCallClassInstaller(DIF_REGISTERDEVICE): {e}"))?;
        Ok(())
    })();
    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(hset);
    }
    res
}

fn install_virtual_display_driver(install_dir: &Path) -> Result<(), String> {
    let files = unpack_vdd_bundle(VDD_BUNDLE_LZ4)?;
    let vdd_dir = Path::new(VDD_DIR_PATH);
    fs::create_dir_all(vdd_dir).map_err(|e| format!("Create {}: {e}", vdd_dir.display()))?;
    for (name, data) in &files {
        let dst = vdd_dir.join(name);
        if name.eq_ignore_ascii_case("vdd_settings.xml") && dst.exists() {
            continue;
        }
        write_with_retry(&dst, data)?;
    }

    let inf_path = vdd_dir.join("MttVDD.inf");
    let _ = Command::new("pnputil.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/add-driver", &inf_path.to_string_lossy()])
        .output();

    let already_present = has_mttvdd_device();
    if !already_present {
        create_mttvdd_root_device()?;
    }
    call_update_driver_for_pnp(VDD_HWID, &inf_path)?;

    if !already_present {
        let _ = fs::write(install_dir.join(VDD_MANAGED_FLAG), b"1");
    }

    // Wait briefly for Windows PnP enumeration, then detach so the user stays in pure
    // single-monitor mode until they actually share a window.
    std::thread::sleep(std::time::Duration::from_millis(1200));
    let _ = detach_virtual_display();
    Ok(())
}

fn uninstall_virtual_display_driver(install_dir: &Path) {
    let flag = install_dir.join(VDD_MANAGED_FLAG);
    if !flag.exists() {
        return;
    }
    let _ = detach_virtual_display();
    std::thread::sleep(std::time::Duration::from_millis(300));
    if let Ok(hset) = unsafe {
        SetupDiGetClassDevsW(Some(&DISPLAY_CLASS_GUID), PCWSTR::null(), None, DIGCF_PRESENT)
    } {
        let mut idx = 0u32;
        let mut buf = vec![0u8; 512];
        loop {
            let mut dev = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if unsafe { SetupDiEnumDeviceInfo(hset, idx, &mut dev) }.is_err() {
                break;
            }
            let mut req = 0u32;
            if unsafe {
                SetupDiGetDeviceRegistryPropertyW(
                    hset,
                    &dev,
                    SPDRP_HARDWAREID,
                    None,
                    Some(&mut buf),
                    Some(&mut req),
                )
            }
            .is_ok()
            {
                let words = (req as usize / 2).min(buf.len() / 2);
                let mut u16s = Vec::with_capacity(words);
                for chunk in buf[..words * 2].as_chunks::<2>().0 {
                    u16s.push(u16::from_le_bytes([chunk[0], chunk[1]]));
                }
                let txt = String::from_utf16_lossy(&u16s).to_ascii_lowercase();
                if txt.contains("mttvdd") {
                    let _ = unsafe { SetupDiCallClassInstaller(DIF_REMOVE, hset, Some(&dev)) };
                }
            }
            idx += 1;
        }
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(hset);
        }
    }
    let _ = fs::remove_dir_all(VDD_DIR_PATH);
    let _ = fs::remove_file(flag);
}

fn install_with_payload(
    cfg: &InstallConfig,
    raw_exe: &[u8],
    on_progress: &mut dyn FnMut(u8, &str),
) -> Result<InstallReport, String> {
    if raw_exe.len() < 1024 || &raw_exe[0..2] != b"MZ" {
        return Err("Payload is not a valid Windows executable.".into());
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let dir = &cfg.install_dir;
    let scripts_dir = dir.join("scripts");
    let exe = dir.join("ducktape.exe");
    let uninst_exe = dir.join("DuckTape-Uninstall.exe");
    let mut warnings = Vec::new();

    if cfg.stop_running {
        on_progress(18, "Stopping any running DuckTape instance...");
        stop_running_ducktape(dir);
    }

    on_progress(34, &format!("Installing files to {}...", dir.display()));
    fs::create_dir_all(&scripts_dir).map_err(|e| format!("Create install directory: {e}"))?;
    write_with_retry(&exe, raw_exe)?;
    fs::write(dir.join("LICENSE"), LICENSE_TXT).map_err(|e| format!("Write LICENSE: {e}"))?;
    let _ = fs::write(dir.join("THIRD_PARTY_LICENSES.md"), THIRD_PARTY_LICENSES_TXT);
    let _ = fs::remove_file(scripts_dir.join("install-vdd.ps1"));
    fs::write(scripts_dir.join("optimize-wifi.ps1"), OPTIMIZE_WIFI_PS1)
        .map_err(|e| format!("Write optimize-wifi.ps1: {e}"))?;
    let _ = fs::remove_file(scripts_dir.join("optimize-wifi-laptop.ps1"));

    if cfg.is_server && cfg.install_vdd && !VDD_BUNDLE_LZ4.is_empty() {
        on_progress(46, "Installing signed Virtual Display Driver (on-demand)...");
        if let Err(e) = install_virtual_display_driver(dir) {
            warnings.push(format!(
                "Virtual Display Driver skipped ({e}); DuckTape still works in standard mode."
            ));
        }
    }

    if cfg.copy_uninstaller
        && let Ok(self_exe) = env::current_exe()
        && self_exe != uninst_exe
        && let Err(e) = fs::copy(&self_exe, &uninst_exe)
    {
        warnings.push(format!("Could not copy uninstaller: {e}"));
    }

    if cfg.write_registry {
        let kb_size = (raw_exe.len() / 1024).max(512) as u32;
        if let Err(e) = write_uninstall_registry(dir, &exe, &uninst_exe, kb_size) {
            warnings.push(format!("Add/Remove Programs registration skipped: {e}"));
        }
    }

    if cfg.shortcuts {
        on_progress(58, "Creating Start Menu and Desktop shortcuts...");
        let prog_data = env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        let start_lnk = prog_data
            .join(r"Microsoft\Windows\Start Menu\Programs")
            .join("DuckTape.lnk");
        if let Err(e) = create_shortcut(
            &start_lnk,
            &exe,
            "DuckTape — Software KVM & App Window Sharing",
        ) {
            warnings.push(format!("Start Menu shortcut failed: {e}"));
        }

        let public_dir = env::var_os("PUBLIC")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public"));
        let desk_lnk = public_dir.join("Desktop").join("DuckTape.lnk");
        if let Err(e) = create_shortcut(
            &desk_lnk,
            &exe,
            "DuckTape — Software KVM & App Window Sharing",
        ) {
            warnings.push(format!("Desktop shortcut failed: {e}"));
        }
    }

    if cfg.firewall {
        on_progress(72, "Configuring Windows Firewall rules...");
        match Command::new(&exe)
            .creation_flags(CREATE_NO_WINDOW)
            .arg("--setup-firewall")
            .output()
        {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                warnings.push(if err.is_empty() {
                    "Firewall rule configuration returned non-zero status.".into()
                } else {
                    format!("Firewall rule warning: {err}")
                });
            }
            Err(e) => warnings.push(format!("Could not invoke firewall setup: {e}")),
        }
    }

    if cfg.autostart {
        on_progress(84, "Configuring Windows sign-in auto-start...");
        match Command::new(&exe)
            .creation_flags(CREATE_NO_WINDOW)
            .arg("--install-autostart")
            .output()
        {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                warnings.push(if err.is_empty() {
                    "Auto-start registration returned non-zero status.".into()
                } else {
                    format!("Auto-start warning: {err}")
                });
            }
            Err(e) => warnings.push(format!("Could not configure auto-start: {e}")),
        }
    }

    if cfg.optimize_wifi {
        on_progress(90, "Optimizing Wi-Fi adapter settings...");
        let _ = Command::new("powershell.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(scripts_dir.join("optimize-wifi.ps1"))
            .output();
    }

    if cfg.launch_after {
        on_progress(98, "Starting DuckTape...");
        let role_arg = if cfg.is_server { "--server" } else { "--client" };
        let mut cmd = Command::new(&exe);
        cmd.arg(role_arg);
        if cfg.silent_launch {
            cmd.arg("--silent");
        }
        // Detach stdio so calling scripts (e.g. Start-Process -Wait) do not block on daemon pipes.
        cmd.creation_flags(0x0000_0008)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Err(e) = cmd.spawn() {
            warnings.push(format!("Could not launch DuckTape automatically: {e}"));
        }
    }

    on_progress(100, "Installation complete.");
    Ok(InstallReport {
        install_dir: dir.clone(),
        warnings,
    })
}

fn perform_install_core(
    cfg: &InstallConfig,
    on_progress: &mut dyn FnMut(u8, &str),
) -> Result<InstallReport, String> {
    on_progress(10, "Decompressing embedded DuckTape binary...");
    let raw_exe = decompress_payload()?;
    install_with_payload(cfg, &raw_exe, on_progress)
}

fn post_status(hwnd_raw: usize, pct: u8, msg: &str) {
    if let Ok(mut g) = STATUS_QUEUE.lock() {
        *g = Some((pct, msg.to_string()));
    }
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd_raw as *mut _)),
            WM_INSTALL_STATUS,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

fn perform_uninstall(dir: &Path, silent: bool, manage_system: bool) -> bool {
    let cap = wide("Uninstall DuckTape");
    if !silent {
        let q = wide("Remove DuckTape from this PC and clear startup & firewall rules?");
        let ans = unsafe {
            MessageBoxW(
                None,
                PCWSTR(q.as_ptr()),
                PCWSTR(cap.as_ptr()),
                MB_YESNO | MB_ICONQUESTION,
            )
        };
        if ans.0 != 6 {
            return false;
        }
    }

    let exe = dir.join("ducktape.exe");
    if manage_system {
        stop_running_ducktape(dir);
        uninstall_virtual_display_driver(dir);
        if exe.exists() {
            let _ = Command::new(&exe)
                .creation_flags(CREATE_NO_WINDOW)
                .arg("--uninstall-autostart")
                .output();
        }
        for rule in ["DuckTape-UDP", "DuckTape-TCP"] {
            let _ = Command::new("netsh.exe")
                .creation_flags(CREATE_NO_WINDOW)
                .args([
                    "advfirewall",
                    "firewall",
                    "delete",
                    "rule",
                    &format!("name={rule}"),
                ])
                .output();
        }
        let prog_data = env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        let _ = fs::remove_file(
            prog_data
                .join(r"Microsoft\Windows\Start Menu\Programs")
                .join("DuckTape.lnk"),
        );
        let public_dir = env::var_os("PUBLIC")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public"));
        let _ = fs::remove_file(public_dir.join("Desktop").join("DuckTape.lnk"));
        unsafe {
            let subkey = wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\DuckTape");
            let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(subkey.as_ptr()));
        }
    }

    // Remove directory directly if possible; schedule deferred cleanup if running uninstaller from inside `dir`.
    if fs::remove_dir_all(dir).is_err() {
        let cmd_str = format!(
            "/c ping 127.0.0.1 -n 2 >nul & rmdir /s /q \"{}\"",
            dir.display()
        );
        let _ = Command::new("cmd.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .raw_arg(cmd_str)
            .spawn();
    }

    if !silent {
        let done = wide("DuckTape has been uninstalled.");
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(done.as_ptr()),
                PCWSTR(cap.as_ptr()),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }
    true
}

fn enable_dark_title_bar(hwnd: HWND) {
    let dark: i32 = 1;
    unsafe {
        if DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20),
            (&raw const dark).cast(),
            std::mem::size_of::<i32>() as u32,
        )
        .is_err()
        {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(19),
                (&raw const dark).cast(),
                std::mem::size_of::<i32>() as u32,
            );
        }
    }
}

fn load_icon_bitmap(rt: &ID2D1HwndRenderTarget, hicon: HICON) -> Option<ID2D1Bitmap> {
    if hicon.is_invalid() {
        return None;
    }
    unsafe {
        let mut info = ICONINFO::default();
        if GetIconInfo(hicon, &mut info).is_err() || info.hbmColor.is_invalid() {
            if !info.hbmMask.is_invalid() {
                let _ = DeleteObject(info.hbmMask.into());
            }
            return None;
        }
        let mut bm = BITMAP::default();
        let got = GetObjectW(
            info.hbmColor.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast()),
        );
        let w = bm.bmWidth.max(0) as u32;
        let h = bm.bmHeight.max(0) as u32;
        let mut bmp_res = None;
        if got > 0 && w > 0 && h > 0 {
            let mut pixels = vec![0u8; (w * h * 4) as usize];
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            let lines = GetDIBits(
                dc,
                info.hbmColor,
                0,
                h,
                Some(pixels.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            let _ = DeleteDC(dc);
            if lines > 0 {
                let any_alpha = pixels.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
                for px in pixels.as_chunks_mut::<4>().0 {
                    let a = if any_alpha { u16::from(px[3]) } else { 255 };
                    px[0] = ((u16::from(px[0]) * a + 127) / 255) as u8;
                    px[1] = ((u16::from(px[1]) * a + 127) / 255) as u8;
                    px[2] = ((u16::from(px[2]) * a + 127) / 255) as u8;
                    px[3] = a as u8;
                }
                let props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                };
                bmp_res = rt
                    .CreateBitmap(
                        D2D_SIZE_U {
                            width: w,
                            height: h,
                        },
                        Some(pixels.as_ptr().cast()),
                        w * 4,
                        &props,
                    )
                    .ok();
            }
        }
        let _ = DeleteObject(info.hbmColor.into());
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(info.hbmMask.into());
        }
        bmp_res
    }
}

fn ensure_render_target(st: &mut SetupUiState) -> Option<ID2D1HwndRenderTarget> {
    if let Some(rt) = &st.rt {
        return Some(rt.clone());
    }
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(st.hwnd, &mut rc);
    }
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        ..Default::default()
    };
    let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd: st.hwnd,
        pixelSize: D2D_SIZE_U {
            width: (rc.right - rc.left).max(1) as u32,
            height: (rc.bottom - rc.top).max(1) as u32,
        },
        presentOptions: D2D1_PRESENT_OPTIONS_NONE,
    };
    if let Ok(rt) = unsafe { st.d2d_factory.CreateHwndRenderTarget(&props, &hprops) } {
        unsafe {
            rt.SetDpi(st.dpi as f32, st.dpi as f32);
        }
        st.icon_bmp = load_icon_bitmap(&rt, st.icon_big);
        st.rt = Some(rt.clone());
        return Some(rt);
    }
    None
}

fn draw_text(
    rt: &ID2D1HwndRenderTarget,
    fmt: &IDWriteTextFormat,
    text: &str,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let w: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        rt.DrawText(
            &w,
            fmt,
            &rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

fn render_setup_ui(st: &mut SetupUiState) {
    let Some(rt) = ensure_render_target(st) else {
        return;
    };
    st.hits.clear();

    unsafe {
        rt.BeginDraw();
        rt.Clear(Some(&color(15, 17, 23, 1.0)));

        let b_card = rt.CreateSolidColorBrush(&color(23, 26, 35, 1.0), None).unwrap();
        let b_inset = rt.CreateSolidColorBrush(&color(15, 17, 23, 1.0), None).unwrap();
        let b_border = rt.CreateSolidColorBrush(&color(38, 43, 56, 1.0), None).unwrap();
        let b_border_hi = rt.CreateSolidColorBrush(&color(66, 75, 96, 1.0), None).unwrap();
        let b_btn = rt.CreateSolidColorBrush(&color(32, 37, 51, 1.0), None).unwrap();
        let b_btn_hover = rt.CreateSolidColorBrush(&color(43, 50, 68, 1.0), None).unwrap();
        let b_gold = rt.CreateSolidColorBrush(&color(245, 197, 24, 1.0), None).unwrap();
        let b_gold_hover = rt.CreateSolidColorBrush(&color(255, 212, 59, 1.0), None).unwrap();
        let b_gold_soft = rt.CreateSolidColorBrush(&color(245, 197, 24, 0.13), None).unwrap();
        let b_green = rt.CreateSolidColorBrush(&color(34, 197, 94, 1.0), None).unwrap();
        let b_green_soft = rt.CreateSolidColorBrush(&color(34, 197, 94, 0.14), None).unwrap();
        let b_danger_bg = rt.CreateSolidColorBrush(&color(127, 29, 29, 0.25), None).unwrap();
        let b_danger_fg = rt.CreateSolidColorBrush(&color(248, 113, 113, 1.0), None).unwrap();
        let b_text = rt.CreateSolidColorBrush(&color(243, 244, 246, 1.0), None).unwrap();
        let b_sub = rt.CreateSolidColorBrush(&color(156, 163, 175, 1.0), None).unwrap();
        let b_muted = rt.CreateSolidColorBrush(&color(107, 114, 128, 1.0), None).unwrap();
        let b_dark_txt = rt.CreateSolidColorBrush(&color(15, 17, 23, 1.0), None).unwrap();

        let hover_id = st.hover_id;
        let installing = st.installing;

        // Header card
        let hdr = rrect(20.0, 14.0, LOGICAL_W - 20.0, 78.0, 10.0);
        rt.FillRoundedRectangle(&hdr, &b_card);
        rt.DrawRoundedRectangle(&hdr, &b_border, 1.0, None);
        if let Some(bmp) = &st.icon_bmp {
            let ico_rc = D2D_RECT_F {
                left: 34.0,
                top: 24.0,
                right: 78.0,
                bottom: 68.0,
            };
            rt.DrawBitmap(
                bmp,
                Some(&ico_rc),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        let header_title = if st.already_installed {
            "Update DuckTape"
        } else {
            "Install DuckTape"
        };
        draw_text(
            &rt,
            &st.font_title,
            header_title,
            D2D_RECT_F {
                left: 90.0,
                top: 20.0,
                right: 340.0,
                bottom: 46.0,
            },
            &b_text,
        );
        draw_text(
            &rt,
            &st.font_small,
            "v0.6.0  ·  MIT Open Source  ·  Windows x64",
            D2D_RECT_F {
                left: 90.0,
                top: 46.0,
                right: 360.0,
                bottom: 66.0,
            },
            &b_sub,
        );

        let badge_rect = D2D_RECT_F {
            left: 388.0,
            top: 31.0,
            right: 504.0,
            bottom: 61.0,
        };
        if st.already_installed {
            rt.FillRoundedRectangle(&rrect(badge_rect.left, badge_rect.top, badge_rect.right, badge_rect.bottom, 15.0), &b_green_soft);
            rt.DrawRoundedRectangle(&rrect(badge_rect.left, badge_rect.top, badge_rect.right, badge_rect.bottom, 15.0), &b_green, 1.0, None);
            draw_text(&rt, &st.font_btn, "Installed", badge_rect, &b_green);
        } else {
            rt.FillRoundedRectangle(&rrect(badge_rect.left, badge_rect.top, badge_rect.right, badge_rect.bottom, 15.0), &b_inset);
            rt.DrawRoundedRectangle(&rrect(badge_rect.left, badge_rect.top, badge_rect.right, badge_rect.bottom, 15.0), &b_border, 1.0, None);
            draw_text(&rt, &st.font_btn, "Ready", badge_rect, &b_sub);
        }

        // Role selection
        draw_text(
            &rt,
            &st.font_h2,
            "1. Select Role",
            D2D_RECT_F {
                left: 22.0,
                top: 88.0,
                right: 300.0,
                bottom: 112.0,
            },
            &b_text,
        );

        let role_cards = [
            (
                HIT_ROLE_SERVER,
                true,
                "Server",
                "Shares mouse, keyboard,\nclipboard and display",
                20.0,
                262.0,
            ),
            (
                HIT_ROLE_CLIENT,
                false,
                "Client",
                "Controlled by Server and\nacts as second display",
                278.0,
                520.0,
            ),
        ];
        for (cid, card_is_srv, title, desc, x0, x1) in role_cards {
            let r = D2D_RECT_F {
                left: x0,
                top: 114.0,
                right: x1,
                bottom: 198.0,
            };
            if !installing {
                st.hits.push(HitZone { id: cid, rect: r });
            }
            let selected = st.is_server == card_is_srv;
            let hov = !installing && hover_id == Some(cid);
            let bg = if selected {
                &b_gold_soft
            } else if hov {
                &b_btn_hover
            } else {
                &b_card
            };
            let bd = if selected {
                &b_gold
            } else if hov {
                &b_border_hi
            } else {
                &b_border
            };
            rt.FillRoundedRectangle(&rrect(x0, 114.0, x1, 198.0, 10.0), bg);
            rt.DrawRoundedRectangle(&rrect(x0, 114.0, x1, 198.0, 10.0), bd, if selected { 1.5 } else { 1.0 }, None);

            draw_text(
                &rt,
                &st.font_h2,
                title,
                D2D_RECT_F {
                    left: x0 + 16.0,
                    top: 122.0,
                    right: x1 - 36.0,
                    bottom: 146.0,
                },
                if selected { &b_gold } else { &b_text },
            );
            draw_text(
                &rt,
                &st.font_small,
                desc,
                D2D_RECT_F {
                    left: x0 + 16.0,
                    top: 148.0,
                    right: x1 - 14.0,
                    bottom: 192.0,
                },
                &b_sub,
            );

            let radio = D2D1_ELLIPSE {
                point: pt2(x1 - 20.0, 134.0),
                radiusX: 7.5,
                radiusY: 7.5,
            };
            rt.DrawEllipse(&radio, if selected { &b_gold } else { &b_border_hi }, 1.5, None);
            if selected {
                let inner = D2D1_ELLIPSE {
                    point: radio.point,
                    radiusX: 4.0,
                    radiusY: 4.0,
                };
                rt.FillEllipse(&inner, &b_gold);
            }
        }

        // Options card
        let ocard = rrect(20.0, 212.0, LOGICAL_W - 20.0, 392.0, 10.0);
        rt.FillRoundedRectangle(&ocard, &b_card);
        rt.DrawRoundedRectangle(&ocard, &b_border, 1.0, None);
        draw_text(
            &rt,
            &st.font_h2,
            "2. Options",
            D2D_RECT_F {
                left: 36.0,
                top: 218.0,
                right: 300.0,
                bottom: 242.0,
            },
            &b_text,
        );

        let options = [
            (
                HIT_CHK_VDD,
                st.is_server && st.opt_vdd,
                st.is_server,
                "Install Virtual Display Driver (on-demand hidden 2nd display)",
            ),
            (
                HIT_CHK_FIREWALL,
                st.opt_firewall,
                true,
                "Allow LAN traffic in Windows Firewall (Private & Public)",
            ),
            (
                HIT_CHK_AUTOSTART,
                st.opt_autostart,
                true,
                "Start DuckTape automatically on sign-in",
            ),
            (
                HIT_CHK_SHORTCUTS,
                st.opt_shortcuts,
                true,
                "Create Start Menu & Desktop shortcuts",
            ),
            (
                HIT_CHK_WIFI,
                st.opt_wifi,
                true,
                "Optimize Wi-Fi adapter for low latency (optional)",
            ),
        ];

        for (idx, (oid, checked, enabled, label)) in options.iter().enumerate() {
            let y0 = 248.0 + (idx as f32) * 27.0;
            let row = D2D_RECT_F {
                left: 32.0,
                top: y0,
                right: 506.0,
                bottom: y0 + 26.0,
            };
            if *enabled && !installing {
                st.hits.push(HitZone { id: *oid, rect: row });
            }
            let hov = *enabled && !installing && hover_id == Some(*oid);
            if hov {
                rt.FillRoundedRectangle(&rrect(row.left, row.top, row.right, row.bottom, 5.0), &b_btn);
            }

            let box_l = 38.0;
            let box_t = y0 + 5.0;
            let box_rr = rrect(box_l, box_t, box_l + 16.0, box_t + 16.0, 4.0);
            if *checked {
                rt.FillRoundedRectangle(&box_rr, &b_gold);
                rt.DrawLine(
                    pt2(box_l + 3.5, box_t + 8.5),
                    pt2(box_l + 6.8, box_t + 11.8),
                    &b_dark_txt,
                    2.0,
                    None,
                );
                rt.DrawLine(
                    pt2(box_l + 6.8, box_t + 11.8),
                    pt2(box_l + 12.6, box_t + 4.8),
                    &b_dark_txt,
                    2.0,
                    None,
                );
            } else {
                rt.FillRoundedRectangle(&box_rr, &b_inset);
                rt.DrawRoundedRectangle(
                    &box_rr,
                    if *enabled { &b_border_hi } else { &b_border },
                    1.0,
                    None,
                );
            }

            draw_text(
                &rt,
                &st.font_body,
                label,
                D2D_RECT_F {
                    left: 64.0,
                    top: y0,
                    right: 504.0,
                    bottom: y0 + 26.0,
                },
                if !*enabled {
                    &b_muted
                } else if *checked {
                    &b_text
                } else {
                    &b_sub
                },
            );
        }

        // Status text & Progress bar
        draw_text(
            &rt,
            &st.font_small,
            &st.status_text,
            D2D_RECT_F {
                left: 22.0,
                top: 400.0,
                right: LOGICAL_W - 22.0,
                bottom: 422.0,
            },
            if st.progress_pct == 100 { &b_green } else { &b_sub },
        );

        let track = rrect(20.0, 426.0, LOGICAL_W - 20.0, 436.0, 5.0);
        rt.FillRoundedRectangle(&track, &b_card);
        rt.DrawRoundedRectangle(&track, &b_border, 1.0, None);
        if st.progress_pct > 0 {
            let max_w = (LOGICAL_W - 40.0) * (f32::from(st.progress_pct.min(100)) / 100.0);
            let fill = rrect(20.0, 426.0, (20.0 + max_w).max(30.0), 436.0, 5.0);
            rt.FillRoundedRectangle(&fill, if st.progress_pct == 100 { &b_green } else { &b_gold });
        }

        // Footer action buttons
        if st.already_installed && !installing {
            let urect = D2D_RECT_F {
                left: 20.0,
                top: 452.0,
                right: 126.0,
                bottom: 490.0,
            };
            st.hits.push(HitZone {
                id: HIT_BTN_UNINSTALL,
                rect: urect,
            });
            let hov = hover_id == Some(HIT_BTN_UNINSTALL);
            let urr = rrect(urect.left, urect.top, urect.right, urect.bottom, 7.0);
            rt.FillRoundedRectangle(&urr, if hov { &b_danger_bg } else { &b_card });
            rt.DrawRoundedRectangle(&urr, &b_danger_fg, 1.0, None);
            draw_text(&rt, &st.font_btn, "Uninstall", urect, &b_danger_fg);
        }

        let crect = D2D_RECT_F {
            left: 230.0,
            top: 452.0,
            right: 326.0,
            bottom: 490.0,
        };
        if !installing {
            st.hits.push(HitZone {
                id: HIT_BTN_CANCEL,
                rect: crect,
            });
        }
        let c_hov = !installing && hover_id == Some(HIT_BTN_CANCEL);
        rt.FillRoundedRectangle(
            &rrect(crect.left, crect.top, crect.right, crect.bottom, 7.0),
            if c_hov { &b_btn_hover } else { &b_btn },
        );
        rt.DrawRoundedRectangle(
            &rrect(crect.left, crect.top, crect.right, crect.bottom, 7.0),
            if c_hov { &b_border_hi } else { &b_border },
            1.0,
            None,
        );
        draw_text(
            &rt,
            &st.font_btn,
            "Cancel",
            crect,
            if installing { &b_muted } else { &b_text },
        );

        let irect = D2D_RECT_F {
            left: 338.0,
            top: 452.0,
            right: LOGICAL_W - 20.0,
            bottom: 490.0,
        };
        if !installing {
            st.hits.push(HitZone {
                id: HIT_BTN_INSTALL,
                rect: irect,
            });
        }
        let i_hov = !installing && hover_id == Some(HIT_BTN_INSTALL);
        let install_lbl = if installing {
            "Installing..."
        } else if st.already_installed {
            "Update & Launch"
        } else {
            "Install & Launch"
        };
        rt.FillRoundedRectangle(
            &rrect(irect.left, irect.top, irect.right, irect.bottom, 7.0),
            if installing {
                &b_btn
            } else if i_hov {
                &b_gold_hover
            } else {
                &b_gold
            },
        );
        draw_text(
            &rt,
            &st.font_btn,
            install_lbl,
            irect,
            if installing { &b_sub } else { &b_dark_txt },
        );

        if rt.EndDraw(None, None).is_err() {
            st.rt = None;
            st.icon_bmp = None;
        }
    }
}

fn spawn_install_thread(hwnd: HWND, cfg: InstallConfig) {
    let hwnd_raw = hwnd.0 as usize;
    std::thread::spawn(move || {
        let mut on_prog = |pct: u8, msg: &str| {
            post_status(hwnd_raw, pct, msg);
        };
        let res = perform_install_core(&cfg, &mut on_prog);
        let ok = res.is_ok();
        if let Ok(mut g) = DONE_RESULT.lock() {
            *g = Some(res);
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut _)),
                WM_INSTALL_DONE,
                WPARAM(usize::from(ok)),
                LPARAM(0),
            );
        }
    });
}

fn trigger_setup_action(hwnd: HWND, action: SetupAction) {
    match action {
        SetupAction::StartInstall(cfg) => spawn_install_thread(hwnd, cfg),
        SetupAction::Uninstall => {
            let dir = default_install_dir();
            if perform_uninstall(&dir, false, true) {
                SETUP_UI.with(|cell| {
                    if let Ok(mut b) = cell.try_borrow_mut()
                        && let Some(st) = b.as_mut()
                    {
                        st.already_installed = false;
                        st.progress_pct = 0;
                        st.status_text = "DuckTape removed.".into();
                    }
                });
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }
        SetupAction::CloseWindow => unsafe {
            let _ = DestroyWindow(hwnd);
        },
    }
}

fn run_gui_installer(smoke_mode: bool) -> Result<(), String> {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let inst_dir = default_install_dir();
    let already_installed = inst_dir.join("ducktape.exe").exists();

    let d2d_factory: ID2D1Factory =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
            .map_err(|e| format!("D2D1CreateFactory: {e}"))?;
    let dw_factory: IDWriteFactory =
        unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
            .map_err(|e| format!("DWriteCreateFactory: {e}"))?;

    let make_fmt = |sz: f32, weight, align| -> IDWriteTextFormat {
        unsafe {
            let f = dw_factory
                .CreateTextFormat(
                    PCWSTR(wide("Segoe UI").as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    windows::Win32::Graphics::DirectWrite::DWRITE_FONT_STRETCH_NORMAL,
                    sz,
                    PCWSTR(wide("en-us").as_ptr()),
                )
                .unwrap();
            let _ = f.SetTextAlignment(align);
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            f
        }
    };

    let font_title = make_fmt(19.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING);
    let font_h2 = make_fmt(13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING);
    let font_body = make_fmt(12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING);
    let font_small = make_fmt(11.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING);
    let font_btn = make_fmt(12.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER);

    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let icon_sm = unsafe {
        LoadImageW(
            Some(hinst.into()),
            PCWSTR(std::ptr::without_provenance::<u16>(1)),
            IMAGE_ICON,
            32,
            32,
            LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    };
    let icon_big = unsafe {
        LoadImageW(
            Some(hinst.into()),
            PCWSTR(std::ptr::without_provenance::<u16>(1)),
            IMAGE_ICON,
            64,
            64,
            LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or(icon_sm)
    };

    let cls = wide("DuckTapeSetupWnd");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(setup_wnd_proc),
        hInstance: hinst.into(),
        hIcon: icon_sm,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: PCWSTR(cls.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR(wide("DuckTape Setup").as_ptr()),
            style,
            100,
            100,
            LOGICAL_W as i32,
            LOGICAL_H as i32,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW setup: {e}"))?
    };
    enable_dark_title_bar(hwnd);

    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let scale = dpi as f32 / 96.0;
    let mut win_rc = RECT {
        left: 0,
        top: 0,
        right: (LOGICAL_W * scale).round() as i32,
        bottom: (LOGICAL_H * scale).round() as i32,
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut win_rc, style, false, Default::default(), dpi);
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&raw mut work).cast()),
            Default::default(),
        );
        let ww = win_rc.right - win_rc.left;
        let wh = win_rc.bottom - win_rc.top;
        let x = work.left + ((work.right - work.left - ww).max(0)) / 2;
        let y = work.top + ((work.bottom - work.top - wh).max(0)) / 2;
        let _ = SetWindowPos(hwnd, None, x, y, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);
    }

    let status_text = if already_installed {
        format!("Detected existing install at {}", inst_dir.display())
    } else {
        format!("Ready to install to {}", inst_dir.display())
    };

    SETUP_UI.with(|c| {
        *c.borrow_mut() = Some(SetupUiState {
            hwnd,
            icon_big,
            dpi,
            scale,
            already_installed,
            is_server: true,
            opt_vdd: true,
            opt_firewall: true,
            opt_autostart: true,
            opt_shortcuts: true,
            opt_wifi: false,
            installing: false,
            progress_pct: 0,
            status_text,
            hover_id: None,
            tracking_leave: false,
            hits: Vec::with_capacity(12),
            d2d_factory,
            _dw_factory: dw_factory,
            rt: None,
            icon_bmp: None,
            font_title,
            font_h2,
            font_body,
            font_small,
            font_btn,
        });
    });

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
    }

    if smoke_mode {
        // Exercise Direct2D render + state transitions cleanly, then exit via WM_SMOKE_QUIT.
        SETUP_UI.with(|c| {
            if let Ok(mut b) = c.try_borrow_mut()
                && let Some(st) = b.as_mut()
            {
                render_setup_ui(st);
                st.is_server = false;
                st.opt_wifi = true;
                render_setup_ui(st);
                st.is_server = true;
                render_setup_ui(st);
            }
        });
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_SMOKE_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    SETUP_UI.with(|c| {
        let _ = c.borrow_mut().take();
    });
    Ok(())
}

unsafe extern "system" fn setup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            SETUP_UI.with(|c| {
                if let Ok(mut b) = c.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                    && let Some(rt) = &st.rt
                {
                    let w = (lparam.0 & 0xFFFF) as u32;
                    let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                    let _ = unsafe { rt.Resize(&D2D_SIZE_U { width: w, height: h }) };
                }
            });
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            SETUP_UI.with(|c| {
                if let Ok(mut b) = c.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.dpi = new_dpi.max(96);
                    st.scale = st.dpi as f32 / 96.0;
                    if let Some(rt) = &st.rt {
                        unsafe {
                            rt.SetDpi(st.dpi as f32, st.dpi as f32);
                        }
                    }
                }
            });
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            let (in_client, over_hit) = SETUP_UI
                .with(|c| {
                    c.try_borrow().ok().and_then(|b| {
                        b.as_ref().map(|st| {
                            let x = pt.x as f32 / st.scale;
                            let y = pt.y as f32 / st.scale;
                            let in_c = x >= 0.0 && y >= 0.0 && x <= LOGICAL_W && y <= LOGICAL_H;
                            let hit = st.hits.iter().any(|h| pt_in(h.rect, x, y));
                            (in_c, hit)
                        })
                    })
                })
                .unwrap_or((false, false));
            if in_client && over_hit {
                unsafe {
                    let cur: HCURSOR = LoadCursorW(None, IDC_HAND).unwrap_or_default();
                    SetCursor(Some(cur));
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEMOVE => {
            let mut need_track = false;
            let mut need_repaint = false;
            SETUP_UI.with(|c| {
                if let Ok(mut b) = c.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    let x = (lparam.0 & 0xFFFF) as i16 as f32 / st.scale;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.scale;
                    if !st.tracking_leave {
                        st.tracking_leave = true;
                        need_track = true;
                    }
                    let new_hov = st.hits.iter().find(|h| pt_in(h.rect, x, y)).map(|h| h.id);
                    if new_hov != st.hover_id {
                        st.hover_id = new_hov;
                        need_repaint = true;
                    }
                }
            });
            if need_track {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            if need_repaint {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            SETUP_UI.with(|c| {
                if let Ok(mut b) = c.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                    && (st.tracking_leave || st.hover_id.is_some())
                {
                    st.tracking_leave = false;
                    st.hover_id = None;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut repaint = false;
            let action = SETUP_UI.with(|c| {
                let Ok(mut b) = c.try_borrow_mut() else {
                    return None;
                };
                let st = b.as_mut()?;
                if st.installing {
                    return None;
                }
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / st.scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.scale;
                let hit = st.hits.iter().find(|h| pt_in(h.rect, x, y)).map(|h| h.id)?;
                match hit {
                    HIT_ROLE_SERVER => {
                        st.is_server = true;
                        repaint = true;
                        None
                    }
                    HIT_ROLE_CLIENT => {
                        st.is_server = false;
                        repaint = true;
                        None
                    }
                    HIT_CHK_VDD => {
                        if st.is_server {
                            st.opt_vdd = !st.opt_vdd;
                            repaint = true;
                        }
                        None
                    }
                    HIT_CHK_FIREWALL => {
                        st.opt_firewall = !st.opt_firewall;
                        repaint = true;
                        None
                    }
                    HIT_CHK_AUTOSTART => {
                        st.opt_autostart = !st.opt_autostart;
                        repaint = true;
                        None
                    }
                    HIT_CHK_SHORTCUTS => {
                        st.opt_shortcuts = !st.opt_shortcuts;
                        repaint = true;
                        None
                    }
                    HIT_CHK_WIFI => {
                        st.opt_wifi = !st.opt_wifi;
                        repaint = true;
                        None
                    }
                    HIT_BTN_UNINSTALL => Some(SetupAction::Uninstall),
                    HIT_BTN_CANCEL => Some(SetupAction::CloseWindow),
                    HIT_BTN_INSTALL => {
                        st.installing = true;
                        st.progress_pct = 5;
                        st.status_text = "Starting installation...".into();
                        repaint = true;
                        let mut cfg = InstallConfig::interactive_default();
                        cfg.is_server = st.is_server;
                        cfg.install_vdd = st.is_server && st.opt_vdd;
                        cfg.firewall = st.opt_firewall;
                        cfg.autostart = st.opt_autostart;
                        cfg.shortcuts = st.opt_shortcuts;
                        cfg.optimize_wifi = st.opt_wifi;
                        Some(SetupAction::StartInstall(cfg))
                    }
                    _ => None,
                }
            });
            if repaint {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            if let Some(act) = action {
                trigger_setup_action(hwnd, act);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let action = SETUP_UI.with(|c| {
                let Ok(mut b) = c.try_borrow_mut() else {
                    return None;
                };
                let st = b.as_mut()?;
                if st.installing {
                    return None;
                }
                if vk == VK_RETURN.0 {
                    st.installing = true;
                    st.progress_pct = 5;
                    st.status_text = "Starting installation...".into();
                    let mut cfg = InstallConfig::interactive_default();
                    cfg.is_server = st.is_server;
                    cfg.install_vdd = st.is_server && st.opt_vdd;
                    cfg.firewall = st.opt_firewall;
                    cfg.autostart = st.opt_autostart;
                    cfg.shortcuts = st.opt_shortcuts;
                    cfg.optimize_wifi = st.opt_wifi;
                    Some(SetupAction::StartInstall(cfg))
                } else if vk == VK_ESCAPE.0 {
                    Some(SetupAction::CloseWindow)
                } else {
                    None
                }
            });
            if let Some(act) = action {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                trigger_setup_action(hwnd, act);
            }
            LRESULT(0)
        }
        WM_INSTALL_STATUS => {
            if let Ok(mut g) = STATUS_QUEUE.lock()
                && let Some((pct, txt)) = g.take()
            {
                SETUP_UI.with(|c| {
                    if let Ok(mut b) = c.try_borrow_mut()
                        && let Some(st) = b.as_mut()
                    {
                        st.progress_pct = pct;
                        st.status_text = txt;
                    }
                });
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_INSTALL_DONE => {
            let res = DONE_RESULT.lock().ok().and_then(|mut g| g.take());
            let mut should_close = false;
            SETUP_UI.with(|c| {
                if let Ok(mut b) = c.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.installing = false;
                    match &res {
                        Some(Ok(_)) => {
                            st.already_installed = true;
                            st.progress_pct = 100;
                            st.status_text = "Installation complete.".into();
                            should_close = true;
                        }
                        Some(Err(e)) => {
                            st.progress_pct = 0;
                            st.status_text = format!("Installation failed: {e}");
                        }
                        None => {}
                    }
                }
            });
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            let cap = wide("DuckTape Setup");
            match res {
                Some(Ok(rep)) => {
                    let mut body_str = format!(
                        "DuckTape installed cleanly to {}.\n\nUse the Settings window to pair with your other PC.",
                        rep.install_dir.display()
                    );
                    let flags = if rep.warnings.is_empty() {
                        MB_OK | MB_ICONINFORMATION
                    } else {
                        body_str.push_str("\n\nNotes:\n- ");
                        body_str.push_str(&rep.warnings.join("\n- "));
                        MB_OK | MB_ICONWARNING
                    };
                    let body = wide(&body_str);
                    unsafe {
                        let _ = MessageBoxW(Some(hwnd), PCWSTR(body.as_ptr()), PCWSTR(cap.as_ptr()), flags);
                    }
                }
                Some(Err(err)) => {
                    let body = wide(&err);
                    unsafe {
                        let _ = MessageBoxW(
                            Some(hwnd),
                            PCWSTR(body.as_ptr()),
                            PCWSTR(cap.as_ptr()),
                            MB_OK | MB_ICONERROR,
                        );
                    }
                }
                None => {}
            }
            if should_close {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_SMOKE_QUIT => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let busy = SETUP_UI
                .with(|c| c.try_borrow().ok().and_then(|b| b.as_ref().map(|s| s.installing)))
                .unwrap_or(false);
            if busy {
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = unsafe { BeginPaint(hwnd, &mut ps) };
            SETUP_UI.with(|c| {
                if let Ok(mut b) = c.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    render_setup_ui(st);
                }
            });
            unsafe {
                let _ = EndPaint(hwnd, &ps);
                let _ = ValidateRect(Some(hwnd), None);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn attach_cli_console() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn parse_arg_value(args: &[String], flag: &str) -> Option<String> {
    for i in 0..args.len() {
        if args[i] == flag {
            return args.get(i + 1).cloned();
        }
        if let Some(rest) = args[i].strip_prefix(&format!("{flag}=")) {
            return Some(rest.to_string());
        }
    }
    None
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();

    if has_flag(&args, "--verify-payload") {
        attach_cli_console();
        match decompress_payload() {
            Ok(raw) => {
                let mut h = Sha256::new();
                h.update(&raw);
                let digest = h.finalize();
                let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
                let vdd_info = match unpack_vdd_bundle(VDD_BUNDLE_LZ4) {
                    Ok(files) => format!("vdd_files={} ({} bytes lz4)", files.len(), VDD_BUNDLE_LZ4.len()),
                    Err(_) => "vdd_files=0".to_string(),
                };
                println!(
                    "OK: payload_lz4={} bytes -> ducktape.exe={} bytes | {} | sha256={}",
                    PAYLOAD_LZ4.len(),
                    raw.len(),
                    vdd_info,
                    hex
                );
                return;
            }
            Err(e) => {
                eprintln!("ERR: {e}");
                std::process::exit(1);
            }
        }
    }

    if has_flag(&args, "--uninstall") {
        let silent = has_flag(&args, "--silent");
        if silent {
            attach_cli_console();
        }
        let custom_dir = parse_arg_value(&args, "--install-dir").map(PathBuf::from);
        let manage_system = custom_dir.is_none();
        let dir = custom_dir.unwrap_or_else(default_install_dir);
        let ok = perform_uninstall(&dir, silent, manage_system);
        if silent {
            println!("OK: uninstalled {}", dir.display());
        }
        if !ok {
            std::process::exit(1);
        }
        return;
    }

    if has_flag(&args, "--silent") {
        attach_cli_console();
        let mut cfg = InstallConfig::interactive_default();
        cfg.silent_launch = true;
        if let Some(dir) = parse_arg_value(&args, "--install-dir") {
            cfg.install_dir = PathBuf::from(dir);
            cfg.copy_uninstaller = false;
            cfg.stop_running = false;
        }
        if let Some(role) = parse_arg_value(&args, "--role") {
            cfg.is_server = !role.eq_ignore_ascii_case("client");
        }
        if !cfg.is_server || has_flag(&args, "--no-vdd") {
            cfg.install_vdd = false;
        }
        if has_flag(&args, "--no-firewall") {
            cfg.firewall = false;
        }
        if has_flag(&args, "--no-autostart") {
            cfg.autostart = false;
        }
        if has_flag(&args, "--no-shortcuts") {
            cfg.shortcuts = false;
        }
        if has_flag(&args, "--no-launch") {
            cfg.launch_after = false;
        }
        if has_flag(&args, "--no-registry") {
            cfg.write_registry = false;
        }
        let mut prog = |pct: u8, msg: &str| {
            println!("[{pct:3}%] {msg}");
        };
        match perform_install_core(&cfg, &mut prog) {
            Ok(rep) => {
                println!("OK: installed to {}", rep.install_dir.display());
                for w in rep.warnings {
                    eprintln!("WARN: {w}");
                }
            }
            Err(e) => {
                eprintln!("ERR: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if has_flag(&args, "--smoke-ui") {
        attach_cli_console();
        match run_gui_installer(true) {
            Ok(()) => {
                println!("OK: installer Direct2D UI smoke check passed");
                return;
            }
            Err(e) => {
                eprintln!("ERR: {e}");
                std::process::exit(1);
            }
        }
    }

    if let Err(e) = run_gui_installer(false) {
        attach_cli_console();
        eprintln!("ERR: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_payload_roundtrip_and_mz_validation() {
        let mut fake_pe = vec![0u8; 2048];
        fake_pe[0] = b'M';
        fake_pe[1] = b'Z';
        let compressed = lz4_flex::compress_prepend_size(&fake_pe);
        let decompressed = lz4_flex::decompress_size_prepended(&compressed).unwrap();
        assert_eq!(decompressed, fake_pe);
        assert_eq!(&decompressed[0..2], b"MZ");
    }

    #[test]
    fn vdd_bundle_pack_and_unpack_roundtrip() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&2u32.to_le_bytes());
        for (name, body) in [("MttVDD.inf", b"inf-data".as_slice()), ("MttVDD.dll", b"dll-bytes".as_slice())] {
            raw.extend_from_slice(&(name.len() as u16).to_le_bytes());
            raw.extend_from_slice(name.as_bytes());
            raw.extend_from_slice(&(body.len() as u32).to_le_bytes());
            raw.extend_from_slice(body);
        }
        let lz4 = lz4_flex::compress_prepend_size(&raw);
        let unpacked = unpack_vdd_bundle(&lz4).expect("unpack synthetic bundle");
        assert_eq!(unpacked.len(), 2);
        assert_eq!(unpacked[0], ("MttVDD.inf".to_string(), b"inf-data".to_vec()));
        assert_eq!(unpacked[1], ("MttVDD.dll".to_string(), b"dll-bytes".to_vec()));

        if !VDD_BUNDLE_LZ4.is_empty() {
            let embedded = unpack_vdd_bundle(VDD_BUNDLE_LZ4).expect("unpack embedded VDD bundle");
            assert_eq!(embedded.len(), 4);
            assert!(embedded.iter().any(|(n, d)| n == "MttVDD.inf" && !d.is_empty()));
            assert!(embedded.iter().any(|(n, d)| n == "MttVDD.dll" && !d.is_empty()));
        }
    }

    #[test]
    fn silent_install_and_cleanup_in_temp_dir() {
        let temp_dir = env::temp_dir().join(format!("ducktape_setup_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);

        let cfg = InstallConfig {
            install_dir: temp_dir.clone(),
            is_server: true,
            install_vdd: false,
            firewall: false,
            autostart: false,
            shortcuts: false,
            optimize_wifi: false,
            write_registry: false,
            copy_uninstaller: false,
            launch_after: false,
            silent_launch: false,
            stop_running: false,
        };

        let mut synthetic_pe = vec![0x90u8; 4096];
        synthetic_pe[0] = b'M';
        synthetic_pe[1] = b'Z';

        let mut steps = Vec::new();
        let rep = install_with_payload(&cfg, &synthetic_pe, &mut |pct, msg| {
            steps.push((pct, msg.to_string()));
        })
        .expect("synthetic install_with_payload");

        assert_eq!(rep.install_dir, temp_dir);
        assert!(temp_dir.join("ducktape.exe").exists());
        assert!(temp_dir.join("LICENSE").exists());
        assert!(temp_dir.join("scripts").join("optimize-wifi.ps1").exists());
        assert_eq!(fs::read(temp_dir.join("ducktape.exe")).unwrap(), synthetic_pe);
        assert!(steps.iter().any(|(p, _)| *p == 100));

        // If real LZ4 payload was embedded during this build, verify roundtrip extraction too.
        if !PAYLOAD_LZ4.is_empty() {
            let mut real_steps = 0usize;
            let real_rep = perform_install_core(&cfg, &mut |_, _| real_steps += 1)
                .expect("real payload install");
            let installed_bytes = fs::read(real_rep.install_dir.join("ducktape.exe")).unwrap();
            assert_eq!(&installed_bytes[0..2], b"MZ");
            assert!(real_steps > 0);
        }

        assert!(perform_uninstall(&temp_dir, true, false));
        assert!(!temp_dir.exists());
    }
}
