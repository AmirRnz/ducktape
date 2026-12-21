use crate::engine::SharedTelemetry;
use crate::os_setup::{
    install_autostart_easy, is_autostart_enabled, setup_firewall_easy, spawn_ipc_server,
    uninstall_autostart_easy,
};
use ducktape_crypto::generate_pairing_pin;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, HICON, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, LoadImageW,
    MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, SetTimer, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu,
    TranslateMessage, WM_APP, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_NULL,
    WM_POWERBROADCAST, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
};
use windows::core::PCWSTR;

const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_TRAY_QUIT: u32 = WM_APP + 2;
const TIMER_TOOLTIP: usize = 1;

const IDM_STATUS: usize = 1001;
const IDM_SETTINGS: usize = 1002;
const IDM_PAIR: usize = 1003;
const IDM_TELEPORT: usize = 1004;
const IDM_TOGGLE_DISPLAY: usize = 1005;
const IDM_GAME_MODE: usize = 1006;
const IDM_INSTALL_VDD: usize = 1007;
const IDM_AUTOSTART: usize = 1008;
const IDM_FIREWALL: usize = 1009;
const IDM_RELEASE_INPUT: usize = 1010;
const IDM_EXIT: usize = 1099;

struct TrayCtx {
    state: Arc<SharedTelemetry>,
    hwnd: HWND,
    nid: NOTIFYICONDATAW,
    wm_taskbar_created: u32,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_tip(dst: &mut [u16; 128], text: &str) {
    dst.fill(0);
    for (i, ch) in text.encode_utf16().take(127).enumerate() {
        dst[i] = ch;
    }
}

fn spawn_self_with_arg(arg: &str) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe).arg(arg).spawn();
    }
}

fn spawn_vdd_script() {
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        for _ in 0..4 {
            let cand = dir.join("scripts").join("install-vdd.ps1");
            if cand.exists() {
                let _ = Command::new("powershell.exe")
                    .creation_flags(0x0000_0010)
                    .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                    .arg(cand)
                    .spawn();
                return;
            }
            if !dir.pop() {
                break;
            }
        }
    }
    let _ = Command::new("powershell.exe")
        .args([
            "-NoExit",
            "-Command",
            "Write-Host 'Run scripts\\install-vdd.ps1 from the DuckTape folder or winget install Parsec.ParsecVDD'",
        ])
        .spawn();
}

pub fn run_tray_daemon(state: Arc<SharedTelemetry>) {
    // Spawn background engine & IPC server
    let eng_state = Arc::clone(&state);
    let eng_thread = std::thread::Builder::new()
        .name("ducktape-engine".into())
        .spawn(move || crate::engine::run_daemon_engine(eng_state))
        .expect("spawn engine");

    let ipc_state = Arc::clone(&state);
    let ipc_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ipc_stop_clone = Arc::clone(&ipc_stop);
    let mut tray_hwnd_holder: Option<HWND> = None;
    let _ = &mut tray_hwnd_holder;

    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let cls_name = wide("DuckTapeTrayWnd");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinst.into(),
        lpszClassName: PCWSTR(cls_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_name.as_ptr()),
            PCWSTR(wide("DuckTape Tray").as_ptr()),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("CreateWindowExW tray")
    };

    let hwnd_raw = hwnd.0 as usize;
    spawn_ipc_server(ipc_stop_clone, move |req| {
        let mut parts = req.splitn(2, ' ');
        let cmd = parts.next().unwrap_or("");
        let arg = parts.next().unwrap_or("").trim();
        match cmd {
            "GET_STATUS" => ipc_state.format_status_line(),
            "RELOAD_CONFIG" => {
                let new_cfg = crate::config::AppConfig::load_or_create();
                ipc_state
                    .game_mode
                    .store(new_cfg.game_mode_rel, Ordering::Release);
                *ipc_state.config.lock().unwrap() = new_cfg;
                ipc_state.reload_flag.store(true, Ordering::Release);
                "OK".into()
            }
            "START_PAIR" => {
                let pin = if arg.is_empty() {
                    generate_pairing_pin()
                } else {
                    arg.to_string()
                };
                *ipc_state.pairing_pin.lock().unwrap() = Some(pin.clone());
                ipc_state.wake_discovery_flag.store(true, Ordering::Release);
                format!("PIN:{pin}")
            }
            "TELEPORT" => {
                ipc_state.teleport_flag.store(true, Ordering::Release);
                "OK".into()
            }
            "TOGGLE_DISPLAY" => {
                ipc_state.toggle_display_flag.store(true, Ordering::Release);
                "OK".into()
            }
            "RELEASE" => {
                ipc_state.force_release_flag.store(true, Ordering::Release);
                "OK".into()
            }
            "QUIT" => {
                ipc_state.stop_flag.store(true, Ordering::Release);
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_TRAY_QUIT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                "BYE".into()
            }
            _ => "ERR:UNKNOWN".into(),
        }
    });

    // Load multi-resolution embedded icon Resource ID 1
    let hicon = unsafe {
        LoadImageW(
            Some(hinst.into()),
            PCWSTR(1usize as *const u16),
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    };

    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: hicon,
        ..Default::default()
    };
    nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    copy_tip(&mut nid.szTip, "DuckTape — Starting...");

    let wm_taskbar_created = unsafe { RegisterWindowMessageW(PCWSTR(wide("TaskbarCreated").as_ptr())) };
    let ctx = Box::new(TrayCtx {
        state: Arc::clone(&state),
        hwnd,
        nid,
        wm_taskbar_created,
    });
    let ctx_ptr = Box::into_raw(ctx);
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ctx_ptr as isize,
        );
        let _ = Shell_NotifyIconW(NIM_ADD, &(*ctx_ptr).nid);
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &(*ctx_ptr).nid);
        SetTimer(Some(hwnd), TIMER_TOOLTIP, 1000, None);
    }

    let mut msg = MSG::default();
    unsafe {
        while windows::Win32::UI::WindowsAndMessaging::GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &(*ctx_ptr).nid);
        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(ctx_ptr));
    }

    ipc_stop.store(true, Ordering::Release);
    state.stop_flag.store(true, Ordering::Release);
    let _ = eng_thread.join();
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ctx_ptr = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
        ) as *mut TrayCtx
    };

    if !ctx_ptr.is_null() {
        let ctx = unsafe { &mut *ctx_ptr };
        if msg == ctx.wm_taskbar_created {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_ADD, &ctx.nid);
                let _ = Shell_NotifyIconW(NIM_SETVERSION, &ctx.nid);
            }
            return LRESULT(0);
        }
    }

    match msg {
        WM_TIMER if wparam.0 == TIMER_TOOLTIP && !ctx_ptr.is_null() => {
            let ctx = unsafe { &mut *ctx_ptr };
            let tip = if ctx.state.linked.load(Ordering::Relaxed) {
                let rtt_ms = ctx.state.rtt_us.load(Ordering::Relaxed) as f32 / 1000.0;
                let peer = ctx.state.peer_name.lock().unwrap().clone();
                let awake = ctx.state.video_awake.load(Ordering::Relaxed);
                let fps = ctx.state.fps.load(Ordering::Relaxed);
                if awake {
                    format!("DuckTape — {peer} ({rtt_ms:.1}ms | {fps} FPS)")
                } else {
                    format!("DuckTape — {peer} ({rtt_ms:.1}ms | KVM Ready)")
                }
            } else {
                let st = ctx.state.status_text.lock().unwrap().clone();
                format!("DuckTape — {st}")
            };
            copy_tip(&mut ctx.nid.szTip, &tip);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &ctx.nid);
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if (wparam.0 as u32 == PBT_APMRESUMEAUTOMATIC || wparam.0 as u32 == PBT_APMRESUMESUSPEND)
                && !ctx_ptr.is_null()
            {
                let ctx = unsafe { &mut *ctx_ptr };
                ctx.state
                    .wake_discovery_flag
                    .store(true, Ordering::Release);
            }
            LRESULT(1)
        }
        WM_TRAY_CALLBACK if !ctx_ptr.is_null() => {
            let ctx = unsafe { &mut *ctx_ptr };
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONDBLCLK {
                spawn_self_with_arg("--settings");
            } else if ev == WM_RBUTTONUP || ev == 0x0405 {
                show_context_menu(ctx);
            }
            LRESULT(0)
        }
        WM_COMMAND if !ctx_ptr.is_null() => {
            let ctx = unsafe { &mut *ctx_ptr };
            let id = wparam.0 & 0xFFFF;
            match id {
                IDM_SETTINGS => spawn_self_with_arg("--settings"),
                IDM_PAIR => {
                    let pin = generate_pairing_pin();
                    *ctx.state.pairing_pin.lock().unwrap() = Some(pin.clone());
                    ctx.state.wake_discovery_flag.store(true, Ordering::Release);
                    let body = wide(&format!(
                        "DuckTape Pairing PIN: {pin}\n\nEnter this same PIN in Settings on your other device."
                    ));
                    let cap = wide("DuckTape — Pair Device");
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                            Some(hwnd),
                            PCWSTR(body.as_ptr()),
                            PCWSTR(cap.as_ptr()),
                            Default::default(),
                        );
                    }
                }
                IDM_TELEPORT => ctx.state.teleport_flag.store(true, Ordering::Release),
                IDM_TOGGLE_DISPLAY => ctx.state.toggle_display_flag.store(true, Ordering::Release),
                IDM_GAME_MODE => {
                    let mut cfg = ctx.state.config.lock().unwrap();
                    cfg.game_mode_rel = !cfg.game_mode_rel;
                    ctx.state
                        .game_mode
                        .store(cfg.game_mode_rel, Ordering::Release);
                    let _ = cfg.save();
                    ctx.state.reload_flag.store(true, Ordering::Release);
                }
                IDM_INSTALL_VDD => spawn_vdd_script(),
                IDM_AUTOSTART => {
                    if is_autostart_enabled() {
                        let _ = uninstall_autostart_easy();
                    } else {
                        let _ = install_autostart_easy();
                    }
                }
                IDM_FIREWALL => {
                    let _ = setup_firewall_easy();
                }
                IDM_RELEASE_INPUT => ctx.state.force_release_flag.store(true, Ordering::Release),
                IDM_EXIT => {
                    ctx.state.stop_flag.store(true, Ordering::Release);
                    unsafe { PostQuitMessage(0) };
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TRAY_QUIT | WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn show_context_menu(ctx: &TrayCtx) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let linked = ctx.state.linked.load(Ordering::Relaxed);
        let status_label = if linked {
            let peer = ctx.state.peer_name.lock().unwrap().clone();
            let rtt = ctx.state.rtt_us.load(Ordering::Relaxed) as f32 / 1000.0;
            format!("Linked: {peer} ({rtt:.1} ms)")
        } else {
            "Status: Searching for peer...".into()
        };
        let _ = AppendMenuW(
            menu,
            MF_STRING | MF_GRAYED,
            IDM_STATUS,
            PCWSTR(wide(&status_label).as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_SETTINGS,
            PCWSTR(wide("Open Settings & Monitor Layout...").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_PAIR,
            PCWSTR(wide("Pair New Device (Show PIN)...").as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_TELEPORT,
            PCWSTR(wide("Send Active Window to Laptop\tCtrl+Alt+Right").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_TOGGLE_DISPLAY,
            PCWSTR(wide("Toggle Laptop / Second Monitor\tCtrl+Alt+Space").as_ptr()),
        );
        let gm_flags = if ctx.state.game_mode.load(Ordering::Relaxed) {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(
            menu,
            gm_flags,
            IDM_GAME_MODE,
            PCWSTR(wide("Game Mode (Relative Mouse)").as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_INSTALL_VDD,
            PCWSTR(wide("Setup Virtual Display Driver...").as_ptr()),
        );
        let as_flags = if is_autostart_enabled() {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(
            menu,
            as_flags,
            IDM_AUTOSTART,
            PCWSTR(wide("Start Automatically with Windows").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_FIREWALL,
            PCWSTR(wide("Configure LocalSubnet Firewall").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_RELEASE_INPUT,
            PCWSTR(wide("Emergency Release Cursor\tCtrl+Alt+Shift+R").as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, IDM_EXIT, PCWSTR(wide("Exit DuckTape").as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(ctx.hwnd);
        let _ = TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, Some(0), ctx.hwnd, None);
        let _ = PostMessageW(Some(ctx.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}
