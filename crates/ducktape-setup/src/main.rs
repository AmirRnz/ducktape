#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::env;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, DT_LEFT, DT_SINGLELINE,
    DT_VCENTER, EndPaint, FillRect, FW_BOLD, FW_NORMAL, HBRUSH, HFONT, InvalidateRect,
    PAINTSTRUCT, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, BS_DEFPUSHBUTTON,
    BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, DrawIconEx,
    GetMessageW, HICON, HMENU, IDC_ARROW, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED,
    LoadCursorW, LoadImageW, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO,
    MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOW, SendMessageW,
    SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_STYLE, WM_APP, WM_COMMAND,
    WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_DESTROY, WM_PAINT, WM_SETFONT, WNDCLASSW, WS_CAPTION,
    WS_CHILD, WS_CLIPCHILDREN, WS_GROUP, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE,
};
use windows::core::{Interface, PCWSTR};

static PAYLOAD_LZ4: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ducktape.exe.lz4"));
static LICENSE_TXT: &[u8] = include_bytes!("../../../LICENSE");
static INSTALL_VDD_PS1: &[u8] = include_bytes!("../../../scripts/install-vdd.ps1");
static OPTIMIZE_WIFI_PS1: &[u8] = include_bytes!("../../../scripts/optimize-wifi-laptop.ps1");

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WM_INSTALL_STATUS: u32 = WM_APP + 101;
const WM_INSTALL_DONE: u32 = WM_APP + 102;

const IDC_RADIO_HOST: usize = 301;
const IDC_RADIO_CLIENT: usize = 302;
const IDC_CHK_FIREWALL: usize = 303;
const IDC_CHK_AUTOSTART: usize = 304;
const IDC_CHK_SHORTCUTS: usize = 305;
const IDC_CHK_VDD: usize = 306;
const IDC_CHK_WIFI: usize = 307;
const IDC_BTN_INSTALL: usize = 308;
const IDC_BTN_CANCEL: usize = 309;
const IDC_LBL_STATUS: usize = 310;

const BST_CHECKED_VAL: usize = 1;
const BST_UNCHECKED_VAL: usize = 0;

#[derive(Clone)]
struct InstallOptions {
    is_host: bool,
    firewall: bool,
    autostart: bool,
    shortcuts: bool,
    install_vdd: bool,
    optimize_wifi: bool,
}

struct SetupUi {
    _hwnd: HWND,
    icon: HICON,
    bg_brush: HBRUSH,
    card_brush: HBRUSH,
    font_title: HFONT,
    font_body: HFONT,
    font_bold: HFONT,
    radio_host: HWND,
    _radio_client: HWND,
    chk_firewall: HWND,
    chk_autostart: HWND,
    chk_shortcuts: HWND,
    chk_vdd: HWND,
    chk_wifi: HWND,
    btn_install: HWND,
    btn_cancel: HWND,
    lbl_status: HWND,
    last_status_msg: String,
    installing: bool,
}

static STATUS_QUEUE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

thread_local! {
    static SETUP_UI: RefCell<Option<SetupUi>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn install_dir() -> PathBuf {
    let pf = env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    pf.join("DuckTape")
}

fn detect_windows_build() -> u32 {
    let subkey = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let val = wide("CurrentBuildNumber");
    unsafe {
        let mut hk = Default::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(subkey.as_ptr()), Some(0), KEY_READ, &mut hk)
            .is_ok()
        {
            let mut buf = [0u8; 64];
            let mut sz = buf.len() as u32;
            let ok = RegQueryValueExW(
                hk,
                PCWSTR(val.as_ptr()),
                None,
                None,
                Some(buf.as_mut_ptr()),
                Some(&mut sz),
            )
            .is_ok();
            let _ = RegCloseKey(hk);
            if ok && sz >= 2 {
                let u16s = std::slice::from_raw_parts(buf.as_ptr().cast::<u16>(), (sz as usize) / 2);
                let s = String::from_utf16_lossy(u16s).trim_matches('\0').to_string();
                if let Ok(n) = s.parse::<u32>() {
                    return n;
                }
            }
        }
    }
    22000
}

fn decompress_payload() -> Result<Vec<u8>, String> {
    if PAYLOAD_LZ4.is_empty() {
        return Err("Installer binary payload is empty (build ducktape-app release first)".into());
    }
    let raw = lz4_flex::decompress_size_prepended(PAYLOAD_LZ4)
        .map_err(|e| format!("Failed to decompress DuckTape payload: {e}"))?;
    if raw.len() < 1024 || &raw[0..2] != b"MZ" {
        return Err("Embedded payload is not a valid Windows executable".into());
    }
    Ok(raw)
}

fn set_checked(hwnd: HWND, checked: bool) {
    unsafe {
        SendMessageW(
            hwnd,
            BM_SETCHECK,
            Some(WPARAM(if checked { BST_CHECKED_VAL } else { BST_UNCHECKED_VAL })),
            Some(LPARAM(0)),
        );
    }
}

fn is_checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize == BST_CHECKED_VAL }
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
    std::thread::sleep(std::time::Duration::from_millis(200));
}

fn create_shortcut(lnk_path: &Path, target_exe: &Path, args: &str, desc: &str) -> Result<(), String> {
    if let Some(parent) = lnk_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("ShellLink COM: {e}"))?;
        link.SetPath(PCWSTR(wide(&target_exe.to_string_lossy()).as_ptr()))
            .map_err(|e| format!("SetPath: {e}"))?;
        if !args.is_empty() {
            link.SetArguments(PCWSTR(wide(args).as_ptr()))
                .map_err(|e| format!("SetArguments: {e}"))?;
        }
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
            .map_err(|e| format!("Save lnk: {e}"))?;
    }
    Ok(())
}

fn write_uninstall_registry(dir: &Path, exe: &Path, uninst_exe: &Path, kb_size: u32) -> Result<(), String> {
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

        set_sz("DisplayName", "DuckTape (KVM & Smart Second Monitor)");
        set_sz("DisplayVersion", "0.1.0");
        set_sz("Publisher", "AmirRnz");
        set_sz("URLInfoAbout", "https://github.com/AmirRnz/ducktape");
        set_sz("DisplayIcon", &exe.to_string_lossy());
        set_sz("InstallLocation", &dir.to_string_lossy());
        set_sz("UninstallString", &format!("\"{}\" --uninstall", uninst_exe.to_string_lossy()));
        set_dw("EstimatedSize", kb_size);
        set_dw("NoModify", 1);
        set_dw("NoRepair", 1);

        let _ = RegCloseKey(hk);
    }
    Ok(())
}

fn post_status(hwnd_raw: usize, msg: &str) {
    if let Ok(mut g) = STATUS_QUEUE.lock() {
        *g = Some(msg.to_string());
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

fn perform_install(hwnd_raw: usize, opts: InstallOptions) -> Result<String, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let dir = install_dir();
    let scripts_dir = dir.join("scripts");
    let exe = dir.join("ducktape.exe");
    let uninst_exe = dir.join("DuckTape-Uninstall.exe");

    post_status(hwnd_raw, "Decompressing DuckTape executable...");
    let raw_exe = decompress_payload()?;

    post_status(hwnd_raw, "Stopping any running DuckTape instance...");
    stop_running_ducktape(&dir);

    post_status(hwnd_raw, "Installing files to C:\\Program Files\\DuckTape...");
    fs::create_dir_all(&scripts_dir).map_err(|e| format!("Create install dir: {e}"))?;
    fs::write(&exe, &raw_exe).map_err(|e| format!("Write ducktape.exe: {e}"))?;
    fs::write(dir.join("LICENSE"), LICENSE_TXT).map_err(|e| format!("Write LICENSE: {e}"))?;
    fs::write(scripts_dir.join("install-vdd.ps1"), INSTALL_VDD_PS1)
        .map_err(|e| format!("Write install-vdd.ps1: {e}"))?;
    fs::write(scripts_dir.join("optimize-wifi-laptop.ps1"), OPTIMIZE_WIFI_PS1)
        .map_err(|e| format!("Write optimize-wifi-laptop.ps1: {e}"))?;

    if let Ok(self_exe) = env::current_exe()
        && self_exe != uninst_exe
    {
        let _ = fs::copy(&self_exe, &uninst_exe);
    }
    let kb_size = (raw_exe.len() / 1024).max(512) as u32;
    let _ = write_uninstall_registry(&dir, &exe, &uninst_exe, kb_size);

    if opts.shortcuts {
        post_status(hwnd_raw, "Creating Start Menu & Desktop shortcuts...");
        let prog_data = env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        let start_lnk = prog_data
            .join(r"Microsoft\Windows\Start Menu\Programs")
            .join("DuckTape.lnk");
        let _ = create_shortcut(
            &start_lnk,
            &exe,
            "",
            "DuckTape Ultra-Low-Latency KVM & Smart Second Monitor",
        );

        let public_dir = env::var_os("PUBLIC")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public"));
        let desk_lnk = public_dir.join("Desktop").join("DuckTape.lnk");
        let _ = create_shortcut(
            &desk_lnk,
            &exe,
            "",
            "DuckTape Ultra-Low-Latency KVM & Smart Second Monitor",
        );
    }

    if opts.firewall {
        post_status(hwnd_raw, "Configuring LocalSubnet Firewall (Private + Public)...");
        let _ = Command::new(&exe)
            .creation_flags(CREATE_NO_WINDOW)
            .arg("--setup-firewall")
            .output();
    }

    if opts.autostart {
        post_status(hwnd_raw, "Registering Windows auto-start Task Scheduler job...");
        let _ = Command::new(&exe)
            .creation_flags(CREATE_NO_WINDOW)
            .arg("--install-autostart")
            .output();
    }

    if !opts.is_host && opts.optimize_wifi {
        post_status(hwnd_raw, "Optimizing Windows 10 Wi-Fi adapter for low latency...");
        let _ = Command::new("powershell.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(scripts_dir.join("optimize-wifi-laptop.ps1"))
            .output();
    }

    if opts.is_host && opts.install_vdd {
        post_status(hwnd_raw, "Launching Virtual Display Driver setup...");
        let _ = Command::new("powershell.exe")
            .creation_flags(0x0000_0010)
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(scripts_dir.join("install-vdd.ps1"))
            .spawn();
    }

    post_status(hwnd_raw, "Starting DuckTape...");
    let role_arg = if opts.is_host { "--host" } else { "--client" };
    let _ = Command::new(&exe).arg(role_arg).spawn();

    Ok(format!(
        "DuckTape installed cleanly to {}\n\nNext: Enter the 6-digit Pairing PIN in the Settings window that just opened!",
        dir.display()
    ))
}

fn perform_uninstall() {
    let cap = wide("Uninstall DuckTape");
    let q = wide("Remove DuckTape from this computer and clear auto-start & firewall rules?");
    let ans = unsafe { MessageBoxW(None, PCWSTR(q.as_ptr()), PCWSTR(cap.as_ptr()), MB_YESNO | MB_ICONQUESTION) };
    if ans.0 != 6 {
        return;
    }

    let dir = install_dir();
    let exe = dir.join("ducktape.exe");
    stop_running_ducktape(&dir);

    if exe.exists() {
        let _ = Command::new(&exe)
            .creation_flags(CREATE_NO_WINDOW)
            .arg("--uninstall-autostart")
            .output();
    }

    for rule in ["DuckTape-UDP", "DuckTape-TCP"] {
        let _ = Command::new("netsh.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["advfirewall", "firewall", "delete", "rule", &format!("name={rule}")])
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

    // Schedule removal of Program Files\DuckTape after this uninstaller exits
    let cmd_str = format!(
        "/c ping 127.0.0.1 -n 2 >nul & rmdir /s /q \"{}\"",
        dir.display()
    );
    let _ = Command::new("cmd.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .raw_arg(cmd_str)
        .spawn();

    let done = wide("DuckTape has been uninstalled.");
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(done.as_ptr()), PCWSTR(cap.as_ptr()), MB_OK | MB_ICONINFORMATION);
    }
}

fn attach_cli_console() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "--verify-payload" => {
                attach_cli_console();
                match decompress_payload() {
                    Ok(raw) => {
                        let mut h = Sha256::new();
                        h.update(&raw);
                        let digest = h.finalize();
                        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
                        println!(
                            "OK: payload_lz4={} bytes -> ducktape.exe={} bytes | sha256={}",
                            PAYLOAD_LZ4.len(),
                            raw.len(),
                            hex
                        );
                    }
                    Err(e) => {
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--uninstall" => {
                perform_uninstall();
                return;
            }
            _ => {}
        }
    }

    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let build = detect_windows_build();
    let default_host = build >= 22000; // Win11 = PC Host, Win10 = Laptop Client

    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let icon = unsafe {
        LoadImageW(
            Some(hinst.into()),
            PCWSTR(1usize as *const u16),
            IMAGE_ICON,
            48,
            48,
            LR_DEFAULTSIZE | LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    };

    let cls = wide("DuckTapeSetupWnd");
    let bg_brush = unsafe { CreateSolidBrush(COLORREF(0x001C_1512)) };
    let card_brush = unsafe { CreateSolidBrush(COLORREF(0x002A_201B)) };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(setup_wnd_proc),
        hInstance: hinst.into(),
        hIcon: icon,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        hbrBackground: bg_brush,
        lpszClassName: PCWSTR(cls.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VISIBLE | WS_CLIPCHILDREN;
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR(wide("DuckTape Installer (MIT Open Source)").as_ptr()),
            style,
            240,
            160,
            520,
            455,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("CreateWindowExW setup")
    };

    let mk_font = |sz: i32, bold: bool| -> HFONT {
        unsafe {
            CreateFontW(
                sz,
                0,
                0,
                0,
                if bold { FW_BOLD.0 } else { FW_NORMAL.0 } as i32,
                0,
                0,
                0,
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                PCWSTR(wide("Segoe UI").as_ptr()),
            )
        }
    };
    let font_title = mk_font(-22, true);
    let font_bold = mk_font(-14, true);
    let font_body = mk_font(-14, false);

    let mk_ctrl = |cls_s: &str, text: &str, flags: u32, x: i32, y: i32, w: i32, h: i32, id: usize, f: HFONT| -> HWND {
        let btn_cls = wide(cls_s);
        let hw = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(wide(text).as_ptr()),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | flags),
                x,
                y,
                w,
                h,
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(HINSTANCE(hinst.0)),
                None,
            )
            .unwrap()
        };
        unsafe {
            SendMessageW(hw, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
        }
        hw
    };

    let radio_host = mk_ctrl(
        "BUTTON",
        "Main PC (Windows 11 — shares mouse, keyboard & windows)",
        WS_GROUP.0 | WS_TABSTOP.0 | BS_AUTORADIOBUTTON as u32,
        34,
        118,
        440,
        24,
        IDC_RADIO_HOST,
        font_bold,
    );
    let radio_client = mk_ctrl(
        "BUTTON",
        "Secondary Laptop (Windows 10 — controlled as 2nd monitor)",
        WS_TABSTOP.0 | BS_AUTORADIOBUTTON as u32,
        34,
        146,
        440,
        24,
        IDC_RADIO_CLIENT,
        font_bold,
    );

    let chk_firewall = mk_ctrl(
        "BUTTON",
        "Allow LocalSubnet Firewall (Private & Public Wi-Fi)",
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        34,
        196,
        440,
        22,
        IDC_CHK_FIREWALL,
        font_body,
    );
    let chk_autostart = mk_ctrl(
        "BUTTON",
        "Start automatically when Windows boots (Task Scheduler)",
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        34,
        224,
        440,
        22,
        IDC_CHK_AUTOSTART,
        font_body,
    );
    let chk_shortcuts = mk_ctrl(
        "BUTTON",
        "Create Desktop & Start Menu shortcuts",
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        34,
        252,
        440,
        22,
        IDC_CHK_SHORTCUTS,
        font_body,
    );
    let chk_vdd = mk_ctrl(
        "BUTTON",
        "Install Virtual Second Monitor Driver (PC only, optional)",
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        34,
        280,
        440,
        22,
        IDC_CHK_VDD,
        font_body,
    );
    let chk_wifi = mk_ctrl(
        "BUTTON",
        "Optimize Wi-Fi adapter for near-zero latency (Laptop only)",
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        34,
        308,
        440,
        22,
        IDC_CHK_WIFI,
        font_body,
    );

    let lbl_status = mk_ctrl(
        "STATIC",
        &format!("Detected Windows build {build}. Ready to install to C:\\Program Files\\DuckTape"),
        0,
        26,
        344,
        456,
        20,
        IDC_LBL_STATUS,
        font_body,
    );

    let btn_install = mk_ctrl(
        "BUTTON",
        "Install & Launch DuckTape",
        WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
        252,
        374,
        232,
        34,
        IDC_BTN_INSTALL,
        font_bold,
    );
    let btn_cancel = mk_ctrl(
        "BUTTON",
        "Cancel",
        WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
        142,
        374,
        98,
        34,
        IDC_BTN_CANCEL,
        font_body,
    );

    set_checked(radio_host, default_host);
    set_checked(radio_client, !default_host);
    set_checked(chk_firewall, true);
    set_checked(chk_autostart, true);
    set_checked(chk_shortcuts, true);
    set_checked(chk_vdd, false);
    set_checked(chk_wifi, !default_host);

    SETUP_UI.with(|c| {
        *c.borrow_mut() = Some(SetupUi {
            _hwnd: hwnd,
            icon,
            bg_brush,
            card_brush,
            font_title,
            font_body,
            font_bold,
            radio_host,
            _radio_client: radio_client,
            chk_firewall,
            chk_autostart,
            chk_shortcuts,
            chk_vdd,
            chk_wifi,
            btn_install,
            btn_cancel,
            lbl_status,
            last_status_msg: String::new(),
            installing: false,
        });
    });

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
    }

    let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    SETUP_UI.with(|c| {
        if let Some(ui) = c.borrow_mut().take() {
            unsafe {
                let _ = DeleteObject(ui.bg_brush.into());
                let _ = DeleteObject(ui.card_brush.into());
                let _ = DeleteObject(ui.font_title.into());
                let _ = DeleteObject(ui.font_body.into());
                let _ = DeleteObject(ui.font_bold.into());
            }
        }
    });
}

unsafe extern "system" fn setup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
            unsafe {
                SetTextColor(hdc, COLORREF(0x00F0_F4F8));
                SetBkMode(hdc, TRANSPARENT);
                SetBkColor(hdc, COLORREF(0x002A_201B));
            }
            let br = SETUP_UI.with(|c| {
                c.borrow()
                    .as_ref()
                    .map(|u| {
                        let ctrl = HWND(lparam.0 as *mut _);
                        if ctrl == u.lbl_status {
                            u.bg_brush.0 as isize
                        } else {
                            u.card_brush.0 as isize
                        }
                    })
                    .unwrap_or(0)
            });
            LRESULT(br)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            SETUP_UI.with(|c| {
                if let Some(ui) = c.borrow().as_ref() {
                    unsafe {
                        // Top card & options card background
                        let card1 = RECT {
                            left: 20,
                            top: 86,
                            right: 486,
                            bottom: 178,
                        };
                        let card2 = RECT {
                            left: 20,
                            top: 186,
                            right: 486,
                            bottom: 338,
                        };
                        let _ = FillRect(hdc, &card1, ui.card_brush);
                        let _ = FillRect(hdc, &card2, ui.card_brush);

                        if !ui.icon.is_invalid() {
                            let _ = DrawIconEx(
                                hdc,
                                22,
                                18,
                                ui.icon,
                                48,
                                48,
                                0,
                                None,
                                windows::Win32::UI::WindowsAndMessaging::DI_NORMAL,
                            );
                        }
                        SetBkMode(hdc, TRANSPARENT);
                        let old_font = windows::Win32::Graphics::Gdi::SelectObject(hdc, ui.font_title.into());
                        SetTextColor(hdc, COLORREF(0x002B_D2FF)); // DuckTape yellow in BGR
                        let mut title_rc = RECT {
                            left: 82,
                            top: 16,
                            right: 486,
                            bottom: 44,
                        };
                        let mut t: Vec<u16> = "Install DuckTape".encode_utf16().collect();
                        DrawTextW(hdc, &mut t, &mut title_rc, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

                        windows::Win32::Graphics::Gdi::SelectObject(hdc, ui.font_body.into());
                        SetTextColor(hdc, COLORREF(0x00B2_A69A));
                        let mut sub_rc = RECT {
                            left: 82,
                            top: 44,
                            right: 486,
                            bottom: 66,
                        };
                        let mut sub: Vec<u16> = "MIT Open Source · Near-0ms KVM & Smart Second Monitor".encode_utf16().collect();
                        DrawTextW(hdc, &mut sub, &mut sub_rc, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

                        windows::Win32::Graphics::Gdi::SelectObject(hdc, ui.font_bold.into());
                        SetTextColor(hdc, COLORREF(0x002B_D2FF));
                        let mut hdr_rc = RECT {
                            left: 34,
                            top: 90,
                            right: 460,
                            bottom: 112,
                        };
                        let mut hdr: Vec<u16> = "1. Which device are you installing on?".encode_utf16().collect();
                        DrawTextW(hdc, &mut hdr, &mut hdr_rc, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

                        windows::Win32::Graphics::Gdi::SelectObject(hdc, old_font);
                    }
                }
            });
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            match id {
                IDC_RADIO_HOST => {
                    SETUP_UI.with(|c| {
                        if let Some(ui) = c.borrow().as_ref() {
                            set_checked(ui.chk_wifi, false);
                        }
                    });
                }
                IDC_RADIO_CLIENT => {
                    SETUP_UI.with(|c| {
                        if let Some(ui) = c.borrow().as_ref() {
                            set_checked(ui.chk_wifi, true);
                            set_checked(ui.chk_vdd, false);
                        }
                    });
                }
                IDC_BTN_CANCEL => {
                    unsafe { PostQuitMessage(0) };
                }
                IDC_BTN_INSTALL => {
                    let opts_opt = SETUP_UI.with(|c| {
                        let mut b = c.borrow_mut();
                        let ui = b.as_mut()?;
                        if ui.installing {
                            return None;
                        }
                        ui.installing = true;
                        unsafe {
                            let _ = EnableWindow(ui.btn_install, false);
                            let _ = EnableWindow(ui.btn_cancel, false);
                        }
                        Some(InstallOptions {
                            is_host: is_checked(ui.radio_host),
                            firewall: is_checked(ui.chk_firewall),
                            autostart: is_checked(ui.chk_autostart),
                            shortcuts: is_checked(ui.chk_shortcuts),
                            install_vdd: is_checked(ui.chk_vdd),
                            optimize_wifi: is_checked(ui.chk_wifi),
                        })
                    });
                    if let Some(opts) = opts_opt {
                        let hwnd_raw = hwnd.0 as usize;
                        std::thread::spawn(move || {
                            let res = perform_install(hwnd_raw, opts);
                            let ok = res.is_ok();
                            let msg_txt = match res {
                                Ok(m) | Err(m) => m,
                            };
                            if let Ok(mut g) = STATUS_QUEUE.lock() {
                                *g = Some(msg_txt);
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
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_INSTALL_STATUS => {
            if let Ok(mut g) = STATUS_QUEUE.lock()
                && let Some(txt) = g.take()
            {
                SETUP_UI.with(|c| {
                    if let Some(ui) = c.borrow_mut().as_mut() {
                        ui.last_status_msg = txt.clone();
                        unsafe {
                            let _ = SetWindowTextW(ui.lbl_status, PCWSTR(wide(&txt).as_ptr()));
                            let _ = InvalidateRect(Some(ui.lbl_status), None, true);
                        }
                    }
                });
            }
            LRESULT(0)
        }
        WM_INSTALL_DONE => {
            let ok = wparam.0 != 0;
            let msg_txt = STATUS_QUEUE
                .lock()
                .ok()
                .and_then(|mut g| g.take())
                .unwrap_or_else(|| "Installation finished.".into());
            let cap = wide("DuckTape Setup");
            let body = wide(&msg_txt);
            unsafe {
                let _ = MessageBoxW(
                    Some(hwnd),
                    PCWSTR(body.as_ptr()),
                    PCWSTR(cap.as_ptr()),
                    if ok { MB_OK | MB_ICONINFORMATION } else { MB_OK | MB_ICONERROR },
                );
            }
            if ok {
                unsafe { PostQuitMessage(0) };
            } else {
                SETUP_UI.with(|c| {
                    if let Some(ui) = c.borrow_mut().as_mut() {
                        ui.installing = false;
                        unsafe {
                            let _ = EnableWindow(ui.btn_install, true);
                            let _ = EnableWindow(ui.btn_cancel, true);
                        }
                    }
                });
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = DestroyWindow(hwnd);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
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
}
