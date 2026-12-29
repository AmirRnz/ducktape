use crate::engine::SharedTelemetry;
use crate::os_setup::{
    install_autostart_easy, is_autostart_enabled, log_event, setup_firewall_easy,
    spawn_ipc_server, uninstall_autostart_easy,
};
use ducktape_crypto::generate_pairing_pin;
use ducktape_video::display::{
    VirtualDisplayStatus, secondary_parking_monitor, virtual_display_status,
};
use ducktape_video::watcher::list_shareable_windows;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification,
    UnregisterPowerSettingNotification,
};
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, EnumWindows, GetClassNameW, GetCursorPos, HICON, IMAGE_ICON, LR_DEFAULTSIZE,
    LR_SHARED, LoadImageW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MF_CHECKED, MF_GRAYED,
    MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, MessageBoxW, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, PBT_POWERSETTINGCHANGE, PostMessageW, PostQuitMessage,
    REGISTER_NOTIFICATION_FLAGS, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    SetTimer, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE,
    WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_LBUTTONDBLCLK, WM_NULL, WM_POWERBROADCAST,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
};
use windows::core::{BOOL, PCWSTR};

const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_TRAY_QUIT: u32 = WM_APP + 2;
const TIMER_TOOLTIP: usize = 1;

const IDM_STATUS: usize = 1001;
const IDM_SETTINGS: usize = 1002;
const IDM_PAIR: usize = 1003;
const IDM_SHARE_ACTIVE: usize = 1004;
const IDM_GAME_MODE: usize = 1006;
const IDM_AUTOSTART: usize = 1008;
const IDM_FIREWALL: usize = 1009;
const IDM_RELEASE_INPUT: usize = 1010;
const IDM_DISCONNECT: usize = 1011;
const IDM_AUTO_CONNECT: usize = 1012;
const IDM_STOP_SHARE: usize = 1015;
const IDM_PARK_SECONDARY: usize = 1017;
const IDM_FENCE_CURSOR: usize = 1018;
const IDM_PARK_SETUP_INFO: usize = 1019;
const IDM_RESCUE_WINDOWS: usize = 1020;
const IDM_CONNECT_PEER_BASE: usize = 1200;
const IDM_SHARE_WIN_BASE: usize = 1300;
const IDM_EXIT: usize = 1099;

struct TrayCtx {
    state: Arc<SharedTelemetry>,
    hwnd: HWND,
    nid: NOTIFYICONDATAW,
    wm_taskbar_created: u32,
    power_notify: Option<HPOWERNOTIFY>,
    menu_peer_ids: Vec<String>,
    menu_share_hwnds: Vec<isize>,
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

/// Close any open DuckTape Settings windows so quitting from tray never leaves UI windows behind.
fn close_all_settings_windows() {
    unsafe extern "system" fn enum_cb(hwnd: HWND, _lparam: LPARAM) -> BOOL {
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(hwnd, &mut buf) };
        if n > 0 {
            let cls = String::from_utf16_lossy(&buf[..n as usize]);
            if cls == "DuckTapeSettingsWnd" {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(0));
    }
}

fn show_toast_box(title: &str, msg: &str, is_err: bool) {
    let w_title = wide(title);
    let w_msg = wide(msg);
    let flags = MB_OK | if is_err { MB_ICONERROR } else { MB_ICONINFORMATION };
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(w_msg.as_ptr()), PCWSTR(w_title.as_ptr()), flags);
    }
}

pub fn run_tray_daemon(state: Arc<SharedTelemetry>) {
    let eng_state = Arc::clone(&state);
    let (tx_eng_done, rx_eng_done) = std::sync::mpsc::channel::<()>();
    let eng_thread = std::thread::Builder::new()
        .name("ducktape-engine".into())
        .spawn(move || {
            crate::engine::run_daemon_engine(eng_state);
            let _ = tx_eng_done.send(());
        })
        .expect("spawn engine");

    let ipc_state = Arc::clone(&state);
    let ipc_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ipc_stop_clone = Arc::clone(&ipc_stop);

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
            "GET_PEERS" => ipc_state.format_peers_response(),
            "RELOAD_CONFIG" => {
                let new_cfg = crate::config::AppConfig::load_or_create();
                ipc_state
                    .game_mode
                    .store(new_cfg.game_mode_rel, Ordering::Release);
                ipc_state
                    .park_on_secondary_display
                    .store(new_cfg.park_on_secondary_display, Ordering::Release);
                ipc_state
                    .fence_parking_cursor
                    .store(new_cfg.fence_parking_cursor, Ordering::Release);
                ipc_state
                    .keep_window_in_background
                    .store(new_cfg.keep_window_in_background, Ordering::Release);
                *ipc_state.config.lock().unwrap() = new_cfg;
                ipc_state.reload_flag.store(true, Ordering::Release);
                "OK".into()
            }
            "SET_AUTO_CONNECT" => {
                let en = arg == "1" || arg.eq_ignore_ascii_case("true");
                {
                    let mut cfg = ipc_state.config.lock().unwrap();
                    cfg.auto_connect = en;
                    let _ = cfg.save();
                }
                if en {
                    ipc_state.manual_disconnect.store(false, Ordering::Release);
                    *ipc_state.manual_target_peer.lock().unwrap() = None;
                    ipc_state.wake_discovery_flag.store(true, Ordering::Release);
                }
                log_event(&format!("Auto-Connect set to {en}"));
                "OK".into()
            }
            "CONNECT_PEER" => {
                if arg.is_empty() {
                    return "ERR:MISSING_PEER_ID".into();
                }
                ipc_state.manual_disconnect.store(false, Ordering::Release);
                *ipc_state.manual_target_peer.lock().unwrap() = Some(arg.to_string());
                let cur_id = ipc_state.connected_peer_id.lock().unwrap().clone();
                if ipc_state.linked.load(Ordering::Acquire)
                    && cur_id.as_deref().is_none_or(|c| !c.eq_ignore_ascii_case(arg))
                {
                    ipc_state
                        .force_disconnect_flag
                        .store(true, Ordering::Release);
                } else {
                    ipc_state.wake_discovery_flag.store(true, Ordering::Release);
                }
                log_event(&format!("Manual connect requested -> {arg}"));
                "OK".into()
            }
            "DISCONNECT" => {
                ipc_state.manual_disconnect.store(true, Ordering::Release);
                *ipc_state.manual_target_peer.lock().unwrap() = None;
                if ipc_state.linked.load(Ordering::Acquire) {
                    ipc_state
                        .force_disconnect_flag
                        .store(true, Ordering::Release);
                }
                log_event("Manual disconnect -> Standby");
                "OK".into()
            }
            "FORGET_PEER" => {
                if arg.is_empty() {
                    return "ERR:MISSING_PEER_ID".into();
                }
                {
                    let mut cfg = ipc_state.config.lock().unwrap();
                    cfg.remove_peer(arg);
                    let _ = cfg.save();
                }
                let cur_id = ipc_state.connected_peer_id.lock().unwrap().clone();
                if cur_id
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(arg))
                {
                    ipc_state
                        .force_disconnect_flag
                        .store(true, Ordering::Release);
                }
                "OK".into()
            }
            "CLEAR_PEERS" => {
                {
                    let mut cfg = ipc_state.config.lock().unwrap();
                    cfg.paired_peers.clear();
                    let _ = cfg.save();
                }
                *ipc_state.manual_target_peer.lock().unwrap() = None;
                ipc_state
                    .force_disconnect_flag
                    .store(true, Ordering::Release);
                "OK".into()
            }
            "START_PAIR" => {
                let pin = if arg.is_empty() {
                    generate_pairing_pin()
                } else {
                    arg.to_string()
                };
                ipc_state.manual_disconnect.store(false, Ordering::Release);
                *ipc_state.manual_target_peer.lock().unwrap() = None;
                *ipc_state.pairing_pin.lock().unwrap() = Some(pin.clone());
                ipc_state.wake_discovery_flag.store(true, Ordering::Release);
                format!("PIN:{pin}")
            }
            "SHARE_WINDOW" | "TELEPORT" => {
                if let Ok(hwnd) = arg.parse::<isize>() {
                    *ipc_state.share_target_hwnd.lock().unwrap() = Some(hwnd);
                } else {
                    ipc_state.share_active_flag.store(true, Ordering::Release);
                }
                "OK".into()
            }
            "STOP_SHARE" | "RETURN_WINDOW" => {
                ipc_state.stop_share_flag.store(true, Ordering::Release);
                "OK".into()
            }
            "RESCUE_WINDOWS" => {
                ipc_state.rescue_vdd_flag.store(true, Ordering::Release);
                "OK".into()
            }
            "RELEASE" => {
                ipc_state.force_release_flag.store(true, Ordering::Release);
                "OK".into()
            }
            "QUIT" => {
                close_all_settings_windows();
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
            PCWSTR(std::ptr::without_provenance::<u16>(1)),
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

    let wm_taskbar_created =
        unsafe { RegisterWindowMessageW(PCWSTR(wide("TaskbarCreated").as_ptr())) };
    let power_notify = unsafe {
        RegisterPowerSettingNotification(
            HANDLE(hwnd.0),
            &GUID_CONSOLE_DISPLAY_STATE,
            REGISTER_NOTIFICATION_FLAGS(0),
        )
        .ok()
    };
    let ctx = Box::new(TrayCtx {
        state: Arc::clone(&state),
        hwnd,
        nid,
        wm_taskbar_created,
        power_notify,
        menu_peer_ids: Vec::new(),
        menu_share_hwnds: Vec::new(),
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
        if let Some(hpn) = (*ctx_ptr).power_notify.take() {
            let _ = UnregisterPowerSettingNotification(hpn);
        }
        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(ctx_ptr));
    }

    close_all_settings_windows();
    ipc_stop.store(true, Ordering::Release);
    state.stop_flag.store(true, Ordering::Release);
    if rx_eng_done
        .recv_timeout(std::time::Duration::from_millis(2500))
        .is_ok()
    {
        let _ = eng_thread.join();
    } else {
        std::process::exit(0);
    }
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
                    format!("DuckTape — {peer} ({rtt_ms:.1} ms | {fps} FPS)")
                } else {
                    format!("DuckTape — {peer} ({rtt_ms:.1} ms | KVM Ready)")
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
        WM_POWERBROADCAST if !ctx_ptr.is_null() => {
            let ctx = unsafe { &mut *ctx_ptr };
            let ev = wparam.0 as u32;
            if ev == PBT_APMRESUMEAUTOMATIC || ev == PBT_APMRESUMESUSPEND {
                ctx.state.wake_discovery_flag.store(true, Ordering::Release);
                ctx.state.rescue_vdd_flag.store(true, Ordering::Release);
            } else if ev == PBT_POWERSETTINGCHANGE && lparam.0 != 0 {
                let pbs = unsafe { &*(lparam.0 as *const POWERBROADCAST_SETTING) };
                if pbs.PowerSetting == GUID_CONSOLE_DISPLAY_STATE && pbs.DataLength >= 1 {
                    let disp_state = pbs.Data[0];
                    // 1 = Display ON (woke from sleep): rescue any displaced windows & detach idle VDD!
                    if disp_state == 1 {
                        ctx.state.rescue_vdd_flag.store(true, Ordering::Release);
                    }
                }
            }
            LRESULT(1)
        }
        WM_DISPLAYCHANGE if !ctx_ptr.is_null() => {
            let ctx = unsafe { &mut *ctx_ptr };
            ctx.state.rescue_vdd_flag.store(true, Ordering::Release);
            LRESULT(0)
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
            if (IDM_CONNECT_PEER_BASE..IDM_CONNECT_PEER_BASE + 32).contains(&id) {
                let idx = id - IDM_CONNECT_PEER_BASE;
                if let Some(peer_hex) = ctx.menu_peer_ids.get(idx).cloned() {
                    ctx.state.manual_disconnect.store(false, Ordering::Release);
                    *ctx.state.manual_target_peer.lock().unwrap() = Some(peer_hex.clone());
                    let cur_id = ctx.state.connected_peer_id.lock().unwrap().clone();
                    if ctx.state.linked.load(Ordering::Acquire)
                        && cur_id
                            .as_deref()
                            .is_none_or(|c| !c.eq_ignore_ascii_case(&peer_hex))
                    {
                        ctx.state
                            .force_disconnect_flag
                            .store(true, Ordering::Release);
                    } else {
                        ctx.state.wake_discovery_flag.store(true, Ordering::Release);
                    }
                    log_event(&format!("Tray connect selected -> {peer_hex}"));
                }
                return LRESULT(0);
            }
            if (IDM_SHARE_WIN_BASE..IDM_SHARE_WIN_BASE + 24).contains(&id) {
                let idx = id - IDM_SHARE_WIN_BASE;
                if let Some(&target_hwnd) = ctx.menu_share_hwnds.get(idx) {
                    *ctx.state.share_target_hwnd.lock().unwrap() = Some(target_hwnd);
                }
                return LRESULT(0);
            }
            match id {
                IDM_SETTINGS => spawn_self_with_arg("--settings"),
                IDM_DISCONNECT => {
                    ctx.state.manual_disconnect.store(true, Ordering::Release);
                    *ctx.state.manual_target_peer.lock().unwrap() = None;
                    if ctx.state.linked.load(Ordering::Acquire) {
                        ctx.state
                            .force_disconnect_flag
                            .store(true, Ordering::Release);
                    }
                }
                IDM_AUTO_CONNECT => {
                    let en = {
                        let mut cfg = ctx.state.config.lock().unwrap();
                        cfg.auto_connect = !cfg.auto_connect;
                        let _ = cfg.save();
                        cfg.auto_connect
                    };
                    if en {
                        ctx.state.manual_disconnect.store(false, Ordering::Release);
                        *ctx.state.manual_target_peer.lock().unwrap() = None;
                        ctx.state.wake_discovery_flag.store(true, Ordering::Release);
                    }
                }
                IDM_STOP_SHARE => {
                    ctx.state.stop_share_flag.store(true, Ordering::Release);
                }
                IDM_PARK_SECONDARY => {
                    let en = {
                        let mut cfg = ctx.state.config.lock().unwrap();
                        cfg.park_on_secondary_display = !cfg.park_on_secondary_display;
                        let _ = cfg.save();
                        cfg.park_on_secondary_display
                    };
                    ctx.state
                        .park_on_secondary_display
                        .store(en, Ordering::Release);
                }
                IDM_FENCE_CURSOR => {
                    let en = {
                        let mut cfg = ctx.state.config.lock().unwrap();
                        cfg.fence_parking_cursor = !cfg.fence_parking_cursor;
                        let _ = cfg.save();
                        cfg.fence_parking_cursor
                    };
                    ctx.state
                        .fence_parking_cursor
                        .store(en, Ordering::Release);
                }
                IDM_PARK_SETUP_INFO => {
                    std::thread::spawn(|| {
                        show_toast_box(
                            "Off-Screen Window Parking",
                            "To keep shared apps (Discord, Calculator, Chrome, etc.) completely off your main monitor with 100% native mouse & keyboard support:\n\n1. Run DuckTape-Setup.exe as Server with 'Install Virtual Display Driver' checked (one-click, automatic on-demand attach/detach — stays in single-monitor mode whenever you are not sharing).\n2. Or plug a $3 HDMI/DisplayPort dummy plug into a free GPU port.\n\nDuckTape automatically parks shared windows off-screen, fences your PC mouse off the virtual display, rescues unshared windows after monitor sleep, and returns shared apps to your main monitor as soon as you stop sharing.",
                            false,
                        );
                    });
                }
                IDM_RESCUE_WINDOWS => {
                    ctx.state.rescue_vdd_flag.store(true, Ordering::Release);
                }
                IDM_PAIR => {
                    let pin = generate_pairing_pin();
                    ctx.state.manual_disconnect.store(false, Ordering::Release);
                    *ctx.state.manual_target_peer.lock().unwrap() = None;
                    *ctx.state.pairing_pin.lock().unwrap() = Some(pin.clone());
                    ctx.state.wake_discovery_flag.store(true, Ordering::Release);
                    let body = wide(&format!(
                        "DuckTape Pairing PIN: {pin}\n\nEnter this PIN in DuckTape Settings on the other PC."
                    ));
                    let cap = wide("DuckTape — Pair Device");
                    unsafe {
                        let _ = MessageBoxW(
                            Some(hwnd),
                            PCWSTR(body.as_ptr()),
                            PCWSTR(cap.as_ptr()),
                            Default::default(),
                        );
                    }
                }
                IDM_SHARE_ACTIVE => ctx.state.share_active_flag.store(true, Ordering::Release),
                IDM_GAME_MODE => {
                    let mut cfg = ctx.state.config.lock().unwrap();
                    cfg.game_mode_rel = !cfg.game_mode_rel;
                    ctx.state
                        .game_mode
                        .store(cfg.game_mode_rel, Ordering::Release);
                    let _ = cfg.save();
                    ctx.state.reload_flag.store(true, Ordering::Release);
                }
                IDM_AUTOSTART => {
                    std::thread::spawn(|| {
                        let res = if is_autostart_enabled() {
                            uninstall_autostart_easy()
                        } else {
                            install_autostart_easy()
                        };
                        if let Err(e) = res {
                            show_toast_box("Auto-Start", &e, true);
                        }
                    });
                }
                IDM_FIREWALL => {
                    std::thread::spawn(|| match setup_firewall_easy() {
                        Ok(m) => show_toast_box("Firewall Rules", &m, false),
                        Err(e) => show_toast_box("Firewall Rules", &e, true),
                    });
                }
                IDM_RELEASE_INPUT => ctx.state.force_release_flag.store(true, Ordering::Release),
                IDM_EXIT => {
                    close_all_settings_windows();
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

fn show_context_menu(ctx: &mut TrayCtx) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let linked = ctx.state.linked.load(Ordering::Relaxed);
        let peer = ctx.state.peer_name.lock().unwrap().clone();
        let status_label = if linked {
            let rtt = ctx.state.rtt_us.load(Ordering::Relaxed) as f32 / 1000.0;
            format!("Connected: {peer} ({rtt:.1} ms)")
        } else {
            let st = ctx.state.status_text.lock().unwrap().clone();
            format!("Status: {st}")
        };
        let _ = AppendMenuW(
            menu,
            MF_STRING | MF_GRAYED,
            IDM_STATUS,
            PCWSTR(wide(&status_label).as_ptr()),
        );
        if linked {
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                IDM_DISCONNECT,
                PCWSTR(wide(&format!("Disconnect ({peer})")).as_ptr()),
            );
        }

        // Submenu listing every saved device with live status + exclusive connect action
        ctx.menu_peer_ids.clear();
        if let Ok(sub) = CreatePopupMenu() {
            let peers_raw = ctx.state.format_peers_response();
            let mut count = 0usize;
            for line in peers_raw.lines() {
                let mut cols = line.split('|');
                if cols.next() != Some("PEER") {
                    continue;
                }
                let (Some(hex), Some(name), Some(ip), _, Some(state)) =
                    (cols.next(), cols.next(), cols.next(), cols.next(), cols.next())
                else {
                    continue;
                };
                if count >= 32 {
                    break;
                }
                let text = match state {
                    "connected" => format!("\u{25CF} {name} (Connected)"),
                    "online" if !ip.is_empty() => format!("\u{25CF} {name} (Online · {ip})"),
                    "online" => format!("\u{25CF} {name} (Online)"),
                    _ => format!("\u{25CB} {name} (Offline)"),
                };
                let flags = if state == "connected" {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(
                    sub,
                    flags,
                    IDM_CONNECT_PEER_BASE + count,
                    PCWSTR(wide(&text).as_ptr()),
                );
                ctx.menu_peer_ids.push(hex.to_string());
                count += 1;
            }
            if count == 0 {
                let _ = AppendMenuW(
                    sub,
                    MF_STRING | MF_GRAYED,
                    0,
                    PCWSTR(wide("No paired devices yet").as_ptr()),
                );
            }
            let _ = AppendMenuW(
                menu,
                MF_STRING | MF_POPUP,
                sub.0 as usize,
                PCWSTR(wide("Connect to Device").as_ptr()),
            );
        }

        let auto_conn_on = ctx.state.config.lock().unwrap().auto_connect;
        let ac_flags = if auto_conn_on {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(
            menu,
            ac_flags,
            IDM_AUTO_CONNECT,
            PCWSTR(wide("Auto-Connect Paired Devices").as_ptr()),
        );

        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_SETTINGS,
            PCWSTR(wide("Open Settings...").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_PAIR,
            PCWSTR(wide("Pair New Device...").as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_SHARE_ACTIVE,
            PCWSTR(wide("Share Active Window\tCtrl+Alt+Right").as_ptr()),
        );
        ctx.menu_share_hwnds.clear();
        let shared_title = ctx.state.shared_window_title.lock().unwrap().clone();
        if let Ok(win_sub) = CreatePopupMenu() {
            let wins = list_shareable_windows();
            if wins.is_empty() {
                let _ = AppendMenuW(
                    win_sub,
                    MF_STRING | MF_GRAYED,
                    0,
                    PCWSTR(wide("No open windows found").as_ptr()),
                );
            } else {
                for (i, (wh, title)) in wins.into_iter().take(24).enumerate() {
                    let short: String = title.chars().take(54).collect();
                    let flags = if !shared_title.is_empty() && shared_title == title {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING
                    };
                    let _ = AppendMenuW(
                        win_sub,
                        flags,
                        IDM_SHARE_WIN_BASE + i,
                        PCWSTR(wide(&short).as_ptr()),
                    );
                    ctx.menu_share_hwnds.push(wh);
                }
            }
            let _ = AppendMenuW(
                menu,
                MF_STRING | MF_POPUP,
                win_sub.0 as usize,
                PCWSTR(wide("Share Window").as_ptr()),
            );
        }
        if !shared_title.is_empty() {
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                IDM_STOP_SHARE,
                PCWSTR(wide(&format!("Stop Sharing ({shared_title})")).as_ptr()),
            );
        }
        match virtual_display_status() {
            VirtualDisplayStatus::Attached(sec) => {
                let park_lbl = format!(
                    "Park Shared Window on Virtual Display ({}x{} · Active)",
                    sec.width, sec.height
                );
                let park_flags = if ctx.state.park_on_secondary_display.load(Ordering::Relaxed) {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(
                    menu,
                    park_flags,
                    IDM_PARK_SECONDARY,
                    PCWSTR(wide(&park_lbl).as_ptr()),
                );
                let fence_flags = if ctx.state.fence_parking_cursor.load(Ordering::Relaxed) {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(
                    menu,
                    fence_flags,
                    IDM_FENCE_CURSOR,
                    PCWSTR(wide("Keep PC Mouse off Virtual Display").as_ptr()),
                );
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    IDM_RESCUE_WINDOWS,
                    PCWSTR(wide("Rescue Windows from Virtual Display").as_ptr()),
                );
            }
            VirtualDisplayStatus::StandbyInstalled => {
                let park_flags = if ctx.state.park_on_secondary_display.load(Ordering::Relaxed) {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(
                    menu,
                    park_flags,
                    IDM_PARK_SECONDARY,
                    PCWSTR(wide("Park Shared Window on Virtual Display (On-Demand)").as_ptr()),
                );
                let fence_flags = if ctx.state.fence_parking_cursor.load(Ordering::Relaxed) {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(
                    menu,
                    fence_flags,
                    IDM_FENCE_CURSOR,
                    PCWSTR(wide("Keep PC Mouse off Virtual Display").as_ptr()),
                );
            }
            VirtualDisplayStatus::NotInstalled => {
                if let Some(sec) = secondary_parking_monitor() {
                    let park_lbl = format!(
                        "Park Shared Window on 2nd Display ({}x{})",
                        sec.width, sec.height
                    );
                    let park_flags = if ctx.state.park_on_secondary_display.load(Ordering::Relaxed) {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING
                    };
                    let _ = AppendMenuW(
                        menu,
                        park_flags,
                        IDM_PARK_SECONDARY,
                        PCWSTR(wide(&park_lbl).as_ptr()),
                    );
                    let fence_flags = if ctx.state.fence_parking_cursor.load(Ordering::Relaxed) {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING
                    };
                    let _ = AppendMenuW(
                        menu,
                        fence_flags,
                        IDM_FENCE_CURSOR,
                        PCWSTR(wide("Keep PC Mouse off 2nd Display").as_ptr()),
                    );
                } else {
                    let _ = AppendMenuW(
                        menu,
                        MF_STRING,
                        IDM_PARK_SETUP_INFO,
                        PCWSTR(wide("Hidden 2nd Display Parking (Setup Guide...)").as_ptr()),
                    );
                }
            }
        }
        let gm_flags = if ctx.state.game_mode.load(Ordering::Relaxed) {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(
            menu,
            gm_flags,
            IDM_GAME_MODE,
            PCWSTR(wide("Relative Mouse (Games)").as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let as_flags = if is_autostart_enabled() {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(
            menu,
            as_flags,
            IDM_AUTOSTART,
            PCWSTR(wide("Start with Windows").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_FIREWALL,
            PCWSTR(wide("Configure Firewall Rules").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_RELEASE_INPUT,
            PCWSTR(wide("Release Input\tCtrl+Alt+Shift+R").as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, IDM_EXIT, PCWSTR(wide("Quit DuckTape").as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(ctx.hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            Some(0),
            ctx.hwnd,
            None,
        );
        let _ = PostMessageW(Some(ctx.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}
