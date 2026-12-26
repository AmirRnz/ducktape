use crate::config::{AppConfig, DisplayMode};
use crate::os_setup::{
    install_autostart_easy, install_vdd_easy, is_autostart_enabled, send_ipc_command,
    setup_firewall_easy, uninstall_autostart_easy,
};
use ducktape_crypto::generate_pairing_pin;
use ducktape_protocol::MonitorEdge;
use ducktape_video::CodecPreference;
use ducktape_video::vdd::pick_primary_and_virtual;
use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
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
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWriteCreateFactory,
    IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CreateCompatibleDC, CreateFontW,
    CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, FW_NORMAL,
    GetDIBits, GetObjectW, HBRUSH, HFONT, InvalidateRect, PAINTSTRUCT, ScreenToClient, SetBkColor,
    SetTextColor, ValidateRect,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{EM_SETLIMITTEXT, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, ES_CENTER, ES_LEFT, ES_NUMBER,
    GetClientRect, GetCursorPos, GetIconInfo, GetMessageW, GetWindowTextW, HCURSOR, HICON, HMENU,
    ICONINFO, IDC_ARROW, IDC_HAND, IDC_SIZEALL, IMAGE_ICON, LR_SHARED, LoadCursorW, LoadImageW,
    PostMessageW, PostQuitMessage, RegisterClassW, SPI_GETWORKAREA, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetCursor, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow,
    SystemParametersInfoW, TranslateMessage, WM_APP, WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY,
    WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
    WM_SETCURSOR, WM_SETFONT, WM_SIZE, WM_TIMER, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;
use windows_numerics::Vector2;

const IDC_PIN_EDIT: usize = 201;
const IDC_IP_EDIT: usize = 202;
const TIMER_STATUS: usize = 10;
const WM_APP_ACTION_DONE: u32 = WM_APP + 50;

const LOGICAL_W: f32 = 860.0;
const LOGICAL_H: f32 = 620.0;

static EDIT_BG_BRUSH: AtomicUsize = AtomicUsize::new(0);
static ASYNC_RESULT: Mutex<Option<(String, u8)>> = Mutex::new(None);

const ACTION_NONE: u8 = 0;
const ACTION_AUTOSTART: u8 = 1;
const ACTION_VDD: u8 = 2;

fn pt2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

#[derive(Clone, Copy)]
struct HitZone {
    id: u32,
    rect: D2D_RECT_F,
}

#[derive(Clone)]
struct PeerUiRow {
    id: String,
    hostname: String,
    ip: String,
    state: String,
}

const BTN_ROLE_SERVER: u32 = 1;
const BTN_ROLE_CLIENT: u32 = 2;
const BTN_GEN_PIN: u32 = 3;
const BTN_PAIR_NOW: u32 = 4;
const BTN_CLEAR_PEERS: u32 = 5;
const BTN_CODEC_AUTO: u32 = 6;
const BTN_CODEC_TILE: u32 = 7;
const BTN_CODEC_H264: u32 = 8;
const BTN_RATE_125: u32 = 9;
const BTN_RATE_250: u32 = 10;
const BTN_RATE_500: u32 = 11;
const BTN_SMART_SLEEP: u32 = 12;
const BTN_GAME_MODE: u32 = 13;
const BTN_AUTO_CONNECT: u32 = 14;
const BTN_AUTOSTART: u32 = 15;
const BTN_WIFI_SHIELD: u32 = 16;
const BTN_RESIST: u32 = 17;
const BTN_FIREWALL: u32 = 18;
const BTN_INSTALL_VDD: u32 = 19;
const BTN_SAVE: u32 = 20;
const BTN_MODE_SEAMLESS: u32 = 21;
const BTN_MODE_MONITOR: u32 = 22;
const BTN_PEER_ACT_0: u32 = 30;
const BTN_PEER_ACT_1: u32 = 31;
const BTN_PEER_DEL_0: u32 = 40;
const BTN_PEER_DEL_1: u32 = 41;

enum SideEffect {
    SetPinText(String),
    SaveAndPair { cfg: AppConfig, pin: String },
    SaveConfig(AppConfig),
    SetAutoConnect(bool),
    ConnectPeer(String),
    DisconnectPeer,
    ForgetPeer(String),
    ClearPeers,
    ToggleAutostart(bool),
    SetupFirewall,
    InstallVdd,
}

struct SettingsUiState {
    hwnd: HWND,
    pin_edit: HWND,
    ip_edit: HWND,
    icon_big: HICON,
    edit_font: HFONT,
    dpi: u32,
    scale: f32,
    cfg: AppConfig,
    fingerprint: String,
    vdd_label: String,
    autostart_on: bool,
    status_line: String,
    peers: Vec<PeerUiRow>,
    toast: String,
    toast_is_ok: bool,
    busy_action: bool,
    hover_id: Option<u32>,
    hover_client_tile: bool,
    tracking_leave: bool,
    dragging_client: bool,
    client_drag_pt: (f32, f32),
    client_rect: D2D_RECT_F,
    hits: Vec<HitZone>,
    d2d_factory: ID2D1Factory,
    _dw_factory: IDWriteFactory,
    rt: Option<ID2D1HwndRenderTarget>,
    icon_bmp: Option<ID2D1Bitmap>,
    font_title: IDWriteTextFormat,
    font_h2: IDWriteTextFormat,
    font_body: IDWriteTextFormat,
    font_small: IDWriteTextFormat,
    font_small_r: IDWriteTextFormat,
    font_btn: IDWriteTextFormat,
}

thread_local! {
    static UI_STATE: RefCell<Option<SettingsUiState>> = const { RefCell::new(None) };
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

fn read_hwnd_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
        .trim()
        .to_string()
}

fn parse_status(raw: &str, key: &str) -> String {
    for part in raw.split('|') {
        if let Some((k, v)) = part.split_once('=')
            && k == key
        {
            return v.to_string();
        }
    }
    String::new()
}

fn parse_peers_ipc(raw: &str) -> Vec<PeerUiRow> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let mut cols = line.split('|');
        if cols.next() != Some("PEER") {
            continue;
        }
        if let (Some(id), Some(hostname), Some(ip), _, Some(state)) =
            (cols.next(), cols.next(), cols.next(), cols.next(), cols.next())
        {
            out.push(PeerUiRow {
                id: id.to_string(),
                hostname: hostname.to_string(),
                ip: ip.to_string(),
                state: state.to_string(),
            });
        }
    }
    out
}

fn peers_from_cfg(cfg: &AppConfig) -> Vec<PeerUiRow> {
    cfg.paired_peers
        .iter()
        .map(|p| PeerUiRow {
            id: p.device_id_hex.clone(),
            hostname: p.hostname.clone(),
            ip: p.last_ip.clone().unwrap_or_default(),
            state: "offline".into(),
        })
        .collect()
}

fn detect_vdd_label(pref: &str) -> String {
    let (_, vmon) = pick_primary_and_virtual(Some(pref));
    match vmon {
        Some(m) => format!("Virtual display active ({}x{})", m.width, m.height),
        None => "No virtual display driver (Window Teleport ready)".into(),
    }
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

fn create_scaled_edit_font(scale: f32) -> HFONT {
    let h = -((13.0 * scale).round() as i32).max(11);
    unsafe {
        CreateFontW(
            h,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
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
}

fn layout_child_edits(st: &mut SettingsUiState) {
    let s = st.scale;
    let px = |v: f32| (v * s).round() as i32;
    let new_font = create_scaled_edit_font(s);
    unsafe {
        let _ = SetWindowPos(
            st.pin_edit,
            None,
            px(462.0),
            px(194.0),
            px(110.0),
            px(18.0),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = SetWindowPos(
            st.ip_edit,
            None,
            px(462.0),
            px(243.0),
            px(352.0),
            px(18.0),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        SendMessageW(
            st.pin_edit,
            WM_SETFONT,
            Some(WPARAM(new_font.0 as usize)),
            Some(LPARAM(1)),
        );
        SendMessageW(
            st.ip_edit,
            WM_SETFONT,
            Some(WPARAM(new_font.0 as usize)),
            Some(LPARAM(1)),
        );
        if !st.edit_font.is_invalid() {
            let _ = DeleteObject(st.edit_font.into());
        }
    }
    st.edit_font = new_font;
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

pub fn run_settings_window() {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let cfg = AppConfig::load_or_create();
    let fingerprint = cfg.identity().fingerprint();
    let vdd_label = detect_vdd_label(&cfg.preferred_virtual_monitor);
    let autostart_on = is_autostart_enabled();

    let d2d_factory: ID2D1Factory =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
            .expect("D2D1CreateFactory");
    let dw_factory: IDWriteFactory =
        unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.expect("DWriteCreateFactory");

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
    let font_h2 = make_fmt(14.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING);
    let font_body = make_fmt(12.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING);
    let font_small = make_fmt(11.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING);
    let font_small_r = make_fmt(11.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING);
    let font_btn = make_fmt(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER);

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

    let cls = wide("DuckTapeSettingsWnd");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(settings_wnd_proc),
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
            PCWSTR(wide("DuckTape — Settings").as_ptr()),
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
        .expect("CreateWindowExW settings")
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

    let edit_brush = unsafe { CreateSolidBrush(COLORREF(0x0017_110F)) };
    EDIT_BG_BRUSH.store(edit_brush.0 as usize, Ordering::Release);

    let edit_cls = wide("EDIT");
    let pin_edit = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(edit_cls.as_ptr()),
            PCWSTR(wide("").as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE((ES_CENTER | ES_NUMBER) as u32),
            462,
            194,
            110,
            18,
            Some(hwnd),
            Some(HMENU(IDC_PIN_EDIT as *mut _)),
            Some(hinst.into()),
            None,
        )
        .unwrap()
    };
    unsafe {
        SendMessageW(pin_edit, EM_SETLIMITTEXT, Some(WPARAM(6)), Some(LPARAM(0)));
    }
    let ip_edit = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(edit_cls.as_ptr()),
            PCWSTR(wide(&cfg.peer_ip_override).as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_LEFT as u32),
            462,
            243,
            352,
            18,
            Some(hwnd),
            Some(HMENU(IDC_IP_EDIT as *mut _)),
            Some(hinst.into()),
            None,
        )
        .unwrap()
    };

    let status_line = send_ipc_command("GET_STATUS")
        .unwrap_or_else(|_| "linked=0|standby=0|status=Daemon idle".into());
    let peers = send_ipc_command("GET_PEERS")
        .map(|s| parse_peers_ipc(&s))
        .unwrap_or_else(|_| peers_from_cfg(&cfg));

    UI_STATE.with(|cell| {
        let mut st = SettingsUiState {
            hwnd,
            pin_edit,
            ip_edit,
            icon_big,
            edit_font: HFONT::default(),
            dpi,
            scale,
            cfg,
            fingerprint,
            vdd_label,
            autostart_on,
            status_line,
            peers,
            toast: String::new(),
            toast_is_ok: true,
            busy_action: false,
            hover_id: None,
            hover_client_tile: false,
            tracking_leave: false,
            dragging_client: false,
            client_drag_pt: (0.0, 0.0),
            client_rect: D2D_RECT_F::default(),
            hits: Vec::with_capacity(28),
            d2d_factory,
            _dw_factory: dw_factory,
            rt: None,
            icon_bmp: None,
            font_title,
            font_h2,
            font_body,
            font_small,
            font_small_r,
            font_btn,
        };
        layout_child_edits(&mut st);
        *cell.borrow_mut() = Some(st);
    });

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        SetTimer(Some(hwnd), TIMER_STATUS, 1000, None);
    }

    let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    UI_STATE.with(|cell| {
        if let Some(st) = cell.borrow_mut().take()
            && !st.edit_font.is_invalid()
        {
            unsafe {
                let _ = DeleteObject(st.edit_font.into());
            }
        }
    });
    let old_b = EDIT_BG_BRUSH.swap(0, Ordering::AcqRel);
    if old_b != 0 {
        unsafe {
            let _ = DeleteObject(HBRUSH(old_b as *mut _).into());
        }
    }
}

fn ensure_render_target(st: &mut SettingsUiState) -> Option<ID2D1HwndRenderTarget> {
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

#[allow(clippy::too_many_arguments)]
fn draw_monitor_tile(
    rt: &ID2D1HwndRenderTarget,
    rc: D2D_RECT_F,
    fill: &ID2D1SolidColorBrush,
    border: &ID2D1SolidColorBrush,
    stand: &ID2D1SolidColorBrush,
    label_brush: &ID2D1SolidColorBrush,
    fmt: &IDWriteTextFormat,
    title: &str,
) {
    let cx = (rc.left + rc.right) * 0.5;
    unsafe {
        rt.FillRoundedRectangle(&rrect(rc.left, rc.top, rc.right, rc.bottom, 6.0), fill);
        rt.DrawRoundedRectangle(&rrect(rc.left, rc.top, rc.right, rc.bottom, 6.0), border, 1.5, None);
        rt.FillRectangle(
            &D2D_RECT_F {
                left: cx - 5.0,
                top: rc.bottom,
                right: cx + 5.0,
                bottom: rc.bottom + 6.0,
            },
            stand,
        );
        rt.FillRoundedRectangle(
            &rrect(cx - 18.0, rc.bottom + 5.0, cx + 18.0, rc.bottom + 8.5, 1.75),
            stand,
        );
    }
    draw_text(rt, fmt, title, rc, label_brush);
}

#[allow(clippy::too_many_arguments)]
fn draw_switch(
    rt: &ID2D1HwndRenderTarget,
    r: D2D_RECT_F,
    on: bool,
    hovered: bool,
    b_gold: &ID2D1SolidColorBrush,
    b_gold_hi: &ID2D1SolidColorBrush,
    b_track: &ID2D1SolidColorBrush,
    b_border: &ID2D1SolidColorBrush,
    b_knob_on: &ID2D1SolidColorBrush,
    b_knob_off: &ID2D1SolidColorBrush,
) {
    let radius = (r.bottom - r.top) * 0.5;
    let fill = if on {
        if hovered { b_gold_hi } else { b_gold }
    } else {
        b_track
    };
    let knob_r = radius - 3.0;
    let cy = (r.top + r.bottom) * 0.5;
    let cx = if on {
        r.right - radius
    } else {
        r.left + radius
    };
    let ellipse = D2D1_ELLIPSE {
        point: pt2(cx, cy),
        radiusX: knob_r,
        radiusY: knob_r,
    };
    unsafe {
        rt.FillRoundedRectangle(&rrect(r.left, r.top, r.right, r.bottom, radius), fill);
        if !on {
            rt.DrawRoundedRectangle(
                &rrect(r.left, r.top, r.right, r.bottom, radius),
                b_border,
                1.0,
                None,
            );
        }
        rt.FillEllipse(&ellipse, if on { b_knob_on } else { b_knob_off });
    }
}

fn render_ui(st: &mut SettingsUiState) {
    let Some(rt) = ensure_render_target(st) else {
        return;
    };
    st.hits.clear();

    unsafe {
        rt.BeginDraw();
        rt.Clear(Some(&color(15, 17, 23, 1.0)));

        let b_card = rt.CreateSolidColorBrush(&color(23, 26, 35, 1.0), None).unwrap();
        let b_inset = rt.CreateSolidColorBrush(&color(15, 17, 23, 1.0), None).unwrap();
        let b_grid = rt.CreateSolidColorBrush(&color(26, 30, 41, 1.0), None).unwrap();
        let b_border = rt.CreateSolidColorBrush(&color(38, 43, 56, 1.0), None).unwrap();
        let b_border_hi = rt.CreateSolidColorBrush(&color(66, 75, 96, 1.0), None).unwrap();
        let b_btn = rt.CreateSolidColorBrush(&color(32, 37, 51, 1.0), None).unwrap();
        let b_btn_hover = rt.CreateSolidColorBrush(&color(43, 50, 68, 1.0), None).unwrap();
        let b_gold = rt.CreateSolidColorBrush(&color(245, 197, 24, 1.0), None).unwrap();
        let b_gold_hover = rt.CreateSolidColorBrush(&color(255, 212, 59, 1.0), None).unwrap();
        let b_gold_soft = rt.CreateSolidColorBrush(&color(245, 197, 24, 0.14), None).unwrap();
        let b_green = rt.CreateSolidColorBrush(&color(34, 197, 94, 1.0), None).unwrap();
        let b_green_soft = rt.CreateSolidColorBrush(&color(34, 197, 94, 0.14), None).unwrap();
        let b_amber = rt.CreateSolidColorBrush(&color(245, 158, 11, 1.0), None).unwrap();
        let b_amber_soft = rt.CreateSolidColorBrush(&color(245, 158, 11, 0.14), None).unwrap();
        let b_text = rt.CreateSolidColorBrush(&color(243, 244, 246, 1.0), None).unwrap();
        let b_sub = rt.CreateSolidColorBrush(&color(156, 163, 175, 1.0), None).unwrap();
        let b_muted = rt.CreateSolidColorBrush(&color(107, 114, 128, 1.0), None).unwrap();
        let b_dark_txt = rt.CreateSolidColorBrush(&color(15, 17, 23, 1.0), None).unwrap();

        let hover_id = st.hover_id;
        let push_hit = |hits: &mut Vec<HitZone>, id: u32, rect: D2D_RECT_F| -> bool {
            hits.push(HitZone { id, rect });
            hover_id == Some(id)
        };

        let draw_button = |hits: &mut Vec<HitZone>,
                           id: u32,
                           l: f32,
                           t: f32,
                           r: f32,
                           b: f32,
                           label: &str,
                           primary: bool| {
            let rect = D2D_RECT_F {
                left: l,
                top: t,
                right: r,
                bottom: b,
            };
            let hov = hover_id == Some(id);
            let rr = rrect(l, t, r, b, 6.0);
            if primary {
                rt.FillRoundedRectangle(&rr, if hov { &b_gold_hover } else { &b_gold });
                draw_text(&rt, &st.font_btn, label, rect, &b_dark_txt);
            } else {
                rt.FillRoundedRectangle(&rr, if hov { &b_btn_hover } else { &b_btn });
                rt.DrawRoundedRectangle(&rr, if hov { &b_border_hi } else { &b_border }, 1.0, None);
                draw_text(&rt, &st.font_btn, label, rect, &b_text);
            }
            hits.push(HitZone { id, rect });
        };

        // Header card
        let hdr = rrect(20.0, 14.0, LOGICAL_W - 20.0, 74.0, 10.0);
        rt.FillRoundedRectangle(&hdr, &b_card);
        rt.DrawRoundedRectangle(&hdr, &b_border, 1.0, None);
        if let Some(bmp) = &st.icon_bmp {
            let ico_rc = D2D_RECT_F {
                left: 34.0,
                top: 24.0,
                right: 74.0,
                bottom: 64.0,
            };
            rt.DrawBitmap(
                bmp,
                Some(&ico_rc),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        draw_text(
            &rt,
            &st.font_title,
            "DuckTape",
            D2D_RECT_F {
                left: 86.0,
                top: 20.0,
                right: 300.0,
                bottom: 46.0,
            },
            &b_text,
        );
        draw_text(
            &rt,
            &st.font_small,
            &format!("v0.3.0  ·  Device ID {}", st.fingerprint),
            D2D_RECT_F {
                left: 86.0,
                top: 44.0,
                right: 520.0,
                bottom: 64.0,
            },
            &b_sub,
        );

        let linked = parse_status(&st.status_line, "linked") == "1";
        let standby = parse_status(&st.status_line, "standby") == "1";
        let pill_rect = D2D_RECT_F {
            left: 560.0,
            top: 27.0,
            right: 822.0,
            bottom: 61.0,
        };
        let (pill_bg, pill_fg) = if linked {
            (&b_green_soft, &b_green)
        } else {
            (&b_amber_soft, &b_amber)
        };
        rt.FillRoundedRectangle(&rrect(pill_rect.left, pill_rect.top, pill_rect.right, pill_rect.bottom, 17.0), pill_bg);
        rt.DrawRoundedRectangle(&rrect(pill_rect.left, pill_rect.top, pill_rect.right, pill_rect.bottom, 17.0), pill_fg, 1.0, None);
        let dot = D2D1_ELLIPSE {
            point: pt2(pill_rect.left + 16.0, 44.0),
            radiusX: 4.0,
            radiusY: 4.0,
        };
        rt.FillEllipse(&dot, pill_fg);
        let pill_txt = if linked {
            let rtt = parse_status(&st.status_line, "rtt_us")
                .parse::<f32>()
                .unwrap_or(0.0)
                / 1000.0;
            let peer = parse_status(&st.status_line, "peer");
            format!("Connected · {peer} · {rtt:.1} ms")
        } else if standby {
            "Standby (manual connect)".into()
        } else {
            "Waiting for peer".into()
        };
        draw_text(
            &rt,
            &st.font_small,
            &pill_txt,
            D2D_RECT_F {
                left: pill_rect.left + 28.0,
                top: pill_rect.top,
                right: pill_rect.right - 10.0,
                bottom: pill_rect.bottom,
            },
            pill_fg,
        );

        // Left Card: Display Layout
        let lcard = rrect(20.0, 88.0, 422.0, 354.0, 10.0);
        rt.FillRoundedRectangle(&lcard, &b_card);
        rt.DrawRoundedRectangle(&lcard, &b_border, 1.0, None);
        draw_text(
            &rt,
            &st.font_h2,
            "Display Layout",
            D2D_RECT_F {
                left: 36.0,
                top: 96.0,
                right: 260.0,
                bottom: 120.0,
            },
            &b_text,
        );
        draw_text(
            &rt,
            &st.font_small,
            "Drag Client around Server to match desk",
            D2D_RECT_F {
                left: 165.0,
                top: 97.0,
                right: 406.0,
                bottom: 120.0,
            },
            &b_muted,
        );

        let canvas = rrect(36.0, 128.0, 406.0, 316.0, 8.0);
        rt.FillRoundedRectangle(&canvas, &b_inset);
        rt.DrawRoundedRectangle(&canvas, &b_border, 1.0, None);
        let mut gx = 60.0f32;
        while gx < 406.0 {
            rt.DrawLine(pt2(gx, 129.0), pt2(gx, 315.0), &b_grid, 1.0, None);
            gx += 24.0;
        }
        let mut gy = 152.0f32;
        while gy < 316.0 {
            rt.DrawLine(pt2(37.0, gy), pt2(405.0, gy), &b_grid, 1.0, None);
            gy += 24.0;
        }

        let srv_rc = D2D_RECT_F {
            left: 166.0,
            top: 190.0,
            right: 276.0,
            bottom: 254.0,
        };
        draw_monitor_tile(
            &rt,
            srv_rc,
            &b_btn,
            &b_border_hi,
            &b_border_hi,
            &b_text,
            &st.font_btn,
            "Server",
        );

        let cli_rc = if st.dragging_client {
            D2D_RECT_F {
                left: (st.client_drag_pt.0 - 44.0).clamp(42.0, 314.0),
                top: (st.client_drag_pt.1 - 26.0).clamp(134.0, 254.0),
                right: (st.client_drag_pt.0 + 44.0).clamp(130.0, 400.0),
                bottom: (st.client_drag_pt.1 + 26.0).clamp(186.0, 306.0),
            }
        } else {
            let off_y = (st.cfg.vertical_offset_px as f32 * 0.08).clamp(-28.0, 28.0);
            match st.cfg.client_edge {
                MonitorEdge::Right => D2D_RECT_F {
                    left: srv_rc.right + 12.0,
                    top: srv_rc.top + 6.0 + off_y,
                    right: srv_rc.right + 100.0,
                    bottom: srv_rc.top + 58.0 + off_y,
                },
                MonitorEdge::Left => D2D_RECT_F {
                    left: srv_rc.left - 100.0,
                    top: srv_rc.top + 6.0 + off_y,
                    right: srv_rc.left - 12.0,
                    bottom: srv_rc.top + 58.0 + off_y,
                },
                MonitorEdge::Top => D2D_RECT_F {
                    left: srv_rc.left + 11.0,
                    top: srv_rc.top - 58.0,
                    right: srv_rc.left + 99.0,
                    bottom: srv_rc.top - 6.0,
                },
                MonitorEdge::Bottom => D2D_RECT_F {
                    left: srv_rc.left + 11.0,
                    top: srv_rc.bottom + 14.0,
                    right: srv_rc.left + 99.0,
                    bottom: srv_rc.bottom + 66.0,
                },
            }
        };
        st.client_rect = cli_rc;
        let cli_fill = if st.hover_client_tile || st.dragging_client {
            &b_gold_hover
        } else {
            &b_gold
        };
        draw_monitor_tile(
            &rt,
            cli_rc,
            cli_fill,
            &b_gold_hover,
            &b_gold,
            &b_dark_txt,
            &st.font_btn,
            "Client",
        );

        let seam = match st.cfg.client_edge {
            MonitorEdge::Right => D2D_RECT_F {
                left: srv_rc.right + 2.0,
                top: srv_rc.top + 8.0,
                right: srv_rc.right + 5.0,
                bottom: srv_rc.bottom - 8.0,
            },
            MonitorEdge::Left => D2D_RECT_F {
                left: srv_rc.left - 5.0,
                top: srv_rc.top + 8.0,
                right: srv_rc.left - 2.0,
                bottom: srv_rc.bottom - 8.0,
            },
            MonitorEdge::Top => D2D_RECT_F {
                left: srv_rc.left + 14.0,
                top: srv_rc.top - 4.0,
                right: srv_rc.right - 14.0,
                bottom: srv_rc.top - 1.0,
            },
            MonitorEdge::Bottom => D2D_RECT_F {
                left: srv_rc.left + 14.0,
                top: srv_rc.bottom + 9.0,
                right: srv_rc.right - 14.0,
                bottom: srv_rc.bottom + 12.0,
            },
        };
        rt.FillRoundedRectangle(&rrect(seam.left, seam.top, seam.right, seam.bottom, 1.5), &b_gold);

        draw_text(
            &rt,
            &st.font_small,
            &format!(
                "Active Edge: {:?}  ·  Vertical Offset: {} px",
                st.cfg.client_edge, st.cfg.vertical_offset_px
            ),
            D2D_RECT_F {
                left: 36.0,
                top: 324.0,
                right: 406.0,
                bottom: 346.0,
            },
            &b_sub,
        );

        // Right Card: Role & Pairing
        let rcard = rrect(438.0, 88.0, LOGICAL_W - 20.0, 354.0, 10.0);
        rt.FillRoundedRectangle(&rcard, &b_card);
        rt.DrawRoundedRectangle(&rcard, &b_border, 1.0, None);
        draw_text(
            &rt,
            &st.font_h2,
            "Role & Pairing",
            D2D_RECT_F {
                left: 454.0,
                top: 94.0,
                right: 680.0,
                bottom: 116.0,
            },
            &b_text,
        );

        let is_client = st.cfg.is_client();
        rt.FillRoundedRectangle(&rrect(454.0, 120.0, 824.0, 150.0, 7.0), &b_inset);
        rt.DrawRoundedRectangle(&rrect(454.0, 120.0, 824.0, 150.0, 7.0), &b_border, 1.0, None);

        let srv_seg = D2D_RECT_F {
            left: 457.0,
            top: 123.0,
            right: 638.0,
            bottom: 147.0,
        };
        let cli_seg = D2D_RECT_F {
            left: 640.0,
            top: 123.0,
            right: 821.0,
            bottom: 147.0,
        };
        let srv_hov = push_hit(&mut st.hits, BTN_ROLE_SERVER, srv_seg);
        let cli_hov = push_hit(&mut st.hits, BTN_ROLE_CLIENT, cli_seg);
        if !is_client {
            rt.FillRoundedRectangle(&rrect(srv_seg.left, srv_seg.top, srv_seg.right, srv_seg.bottom, 5.0), if srv_hov { &b_gold_hover } else { &b_gold });
            draw_text(&rt, &st.font_btn, "Server", srv_seg, &b_dark_txt);
            if cli_hov {
                rt.FillRoundedRectangle(&rrect(cli_seg.left, cli_seg.top, cli_seg.right, cli_seg.bottom, 5.0), &b_btn_hover);
            }
            draw_text(&rt, &st.font_btn, "Client", cli_seg, &b_sub);
        } else {
            if srv_hov {
                rt.FillRoundedRectangle(&rrect(srv_seg.left, srv_seg.top, srv_seg.right, srv_seg.bottom, 5.0), &b_btn_hover);
            }
            draw_text(&rt, &st.font_btn, "Server", srv_seg, &b_sub);
            rt.FillRoundedRectangle(&rrect(cli_seg.left, cli_seg.top, cli_seg.right, cli_seg.bottom, 5.0), if cli_hov { &b_gold_hover } else { &b_gold });
            draw_text(&rt, &st.font_btn, "Client", cli_seg, &b_dark_txt);
        }

        let role_desc = if is_client {
            "Receives mouse, keyboard and extended display from Server"
        } else {
            "Shares mouse, keyboard, clipboard and display with Client"
        };
        draw_text(
            &rt,
            &st.font_small,
            role_desc,
            D2D_RECT_F {
                left: 454.0,
                top: 152.0,
                right: 824.0,
                bottom: 168.0,
            },
            &b_muted,
        );

        draw_text(
            &rt,
            &st.font_small,
            "Pairing PIN (pair once — remembered automatically)",
            D2D_RECT_F {
                left: 454.0,
                top: 171.0,
                right: 824.0,
                bottom: 187.0,
            },
            &b_sub,
        );
        rt.FillRoundedRectangle(&rrect(454.0, 189.0, 580.0, 217.0, 6.0), &b_inset);
        rt.DrawRoundedRectangle(&rrect(454.0, 189.0, 580.0, 217.0, 6.0), &b_border_hi, 1.0, None);
        draw_button(&mut st.hits, BTN_GEN_PIN, 590.0, 189.0, 702.0, 217.0, "Generate", false);
        draw_button(&mut st.hits, BTN_PAIR_NOW, 710.0, 189.0, 824.0, 217.0, "Pair", true);

        draw_text(
            &rt,
            &st.font_small,
            "Direct Peer IP (optional fallback)",
            D2D_RECT_F {
                left: 454.0,
                top: 220.0,
                right: 760.0,
                bottom: 236.0,
            },
            &b_sub,
        );
        rt.FillRoundedRectangle(&rrect(454.0, 238.0, 824.0, 266.0, 6.0), &b_inset);
        rt.DrawRoundedRectangle(&rrect(454.0, 238.0, 824.0, 266.0, 6.0), &b_border_hi, 1.0, None);

        let dev_hdr = format!("Saved Devices ({})", st.peers.len());
        draw_text(
            &rt,
            &st.font_small,
            &dev_hdr,
            D2D_RECT_F {
                left: 454.0,
                top: 271.0,
                right: 740.0,
                bottom: 291.0,
            },
            &b_sub,
        );
        if !st.peers.is_empty() {
            draw_button(&mut st.hits, BTN_CLEAR_PEERS, 764.0, 271.0, 824.0, 290.0, "Clear All", false);
        }

        if st.peers.is_empty() {
            rt.FillRoundedRectangle(&rrect(454.0, 296.0, 824.0, 344.0, 6.0), &b_inset);
            rt.DrawRoundedRectangle(&rrect(454.0, 296.0, 824.0, 344.0, 6.0), &b_border, 1.0, None);
            draw_text(
                &rt,
                &st.font_small,
                "No paired devices yet — generate a 6-digit PIN above to pair once.",
                D2D_RECT_F {
                    left: 466.0,
                    top: 296.0,
                    right: 814.0,
                    bottom: 344.0,
                },
                &b_muted,
            );
        } else {
            let act_ids = [BTN_PEER_ACT_0, BTN_PEER_ACT_1];
            let del_ids = [BTN_PEER_DEL_0, BTN_PEER_DEL_1];
            for (idx, p) in st.peers.iter().take(2).enumerate() {
                let y0 = 294.0 + (idx as f32) * 29.0;
                let y1 = y0 + 25.0;
                rt.FillRoundedRectangle(&rrect(454.0, y0, 700.0, y1, 5.0), &b_inset);
                rt.DrawRoundedRectangle(&rrect(454.0, y0, 700.0, y1, 5.0), &b_border, 1.0, None);
                let dot_brush = match p.state.as_str() {
                    "connected" => &b_green,
                    "online" => &b_gold,
                    _ => &b_muted,
                };
                let pdot = D2D1_ELLIPSE {
                    point: pt2(466.0, (y0 + y1) * 0.5),
                    radiusX: 3.8,
                    radiusY: 3.8,
                };
                rt.FillEllipse(&pdot, dot_brush);
                let row_txt = if p.ip.is_empty() {
                    p.hostname.clone()
                } else {
                    format!("{} · {}", p.hostname, p.ip)
                };
                draw_text(
                    &rt,
                    &st.font_small,
                    &row_txt,
                    D2D_RECT_F {
                        left: 476.0,
                        top: y0,
                        right: 696.0,
                        bottom: y1,
                    },
                    &b_text,
                );
                let act_lbl = if p.state == "connected" {
                    "Disconnect"
                } else {
                    "Connect"
                };
                draw_button(
                    &mut st.hits,
                    act_ids[idx],
                    706.0,
                    y0,
                    792.0,
                    y1,
                    act_lbl,
                    p.state != "connected",
                );
                draw_button(&mut st.hits, del_ids[idx], 797.0, y0, 824.0, y1, "×", false);
            }
        }

        // Bottom Card: Performance & System
        let bcard = rrect(20.0, 364.0, LOGICAL_W - 20.0, 558.0, 10.0);
        rt.FillRoundedRectangle(&bcard, &b_card);
        rt.DrawRoundedRectangle(&bcard, &b_border, 1.0, None);
        draw_text(
            &rt,
            &st.font_h2,
            "Performance & System",
            D2D_RECT_F {
                left: 36.0,
                top: 372.0,
                right: 320.0,
                bottom: 394.0,
            },
            &b_text,
        );
        draw_text(
            &rt,
            &st.font_small_r,
            &st.vdd_label,
            D2D_RECT_F {
                left: 340.0,
                top: 372.0,
                right: 824.0,
                bottom: 394.0,
            },
            &b_muted,
        );
        rt.DrawLine(pt2(432.0, 402.0), pt2(432.0, 548.0), &b_border, 1.0, None);

        // Left column: Display Mode, Video Codec, Mouse Rate, Smart-Sleep, Relative Mouse
        draw_text(
            &rt,
            &st.font_body,
            "Display Mode",
            D2D_RECT_F {
                left: 36.0,
                top: 398.0,
                right: 175.0,
                bottom: 424.0,
            },
            &b_sub,
        );
        rt.FillRoundedRectangle(&rrect(178.0, 398.0, 412.0, 424.0, 6.0), &b_inset);
        rt.DrawRoundedRectangle(&rrect(178.0, 398.0, 412.0, 424.0, 6.0), &b_border, 1.0, None);
        let modes = [
            (BTN_MODE_SEAMLESS, "Window (App)", DisplayMode::SeamlessWindow, 180.0, 294.0),
            (BTN_MODE_MONITOR, "2nd Monitor", DisplayMode::ExtendedMonitor, 296.0, 410.0),
        ];
        for (mid, lbl, md, x0, x1) in modes {
            let r = D2D_RECT_F {
                left: x0,
                top: 400.0,
                right: x1,
                bottom: 422.0,
            };
            let hov = push_hit(&mut st.hits, mid, r);
            if st.cfg.display_mode == md {
                rt.FillRoundedRectangle(&rrect(x0, 400.0, x1, 422.0, 4.0), &b_gold_soft);
                rt.DrawRoundedRectangle(&rrect(x0, 400.0, x1, 422.0, 4.0), &b_gold, 1.0, None);
                draw_text(&rt, &st.font_btn, lbl, r, &b_gold);
            } else {
                if hov {
                    rt.FillRoundedRectangle(&rrect(x0, 400.0, x1, 422.0, 4.0), &b_btn_hover);
                }
                draw_text(&rt, &st.font_btn, lbl, r, &b_sub);
            }
        }

        draw_text(
            &rt,
            &st.font_body,
            "Video Codec",
            D2D_RECT_F {
                left: 36.0,
                top: 430.0,
                right: 175.0,
                bottom: 456.0,
            },
            &b_sub,
        );
        rt.FillRoundedRectangle(&rrect(178.0, 430.0, 412.0, 456.0, 6.0), &b_inset);
        rt.DrawRoundedRectangle(&rrect(178.0, 430.0, 412.0, 456.0, 6.0), &b_border, 1.0, None);
        let codecs = [
            (BTN_CODEC_AUTO, "Auto", CodecPreference::AutoHybrid, 180.0, 256.0),
            (BTN_CODEC_TILE, "Lossless", CodecPreference::DuckTileOnly, 257.0, 333.0),
            (BTN_CODEC_H264, "H.264", CodecPreference::H264Prefer, 334.0, 410.0),
        ];
        for (cid, lbl, pref, x0, x1) in codecs {
            let r = D2D_RECT_F {
                left: x0,
                top: 432.0,
                right: x1,
                bottom: 454.0,
            };
            let hov = push_hit(&mut st.hits, cid, r);
            if st.cfg.codec_mode == pref {
                rt.FillRoundedRectangle(&rrect(x0, 432.0, x1, 454.0, 4.0), &b_gold_soft);
                rt.DrawRoundedRectangle(&rrect(x0, 432.0, x1, 454.0, 4.0), &b_gold, 1.0, None);
                draw_text(&rt, &st.font_btn, lbl, r, &b_gold);
            } else {
                if hov {
                    rt.FillRoundedRectangle(&rrect(x0, 432.0, x1, 454.0, 4.0), &b_btn_hover);
                }
                draw_text(&rt, &st.font_btn, lbl, r, &b_sub);
            }
        }

        // Mouse Rate
        draw_text(
            &rt,
            &st.font_body,
            "Mouse Rate",
            D2D_RECT_F {
                left: 36.0,
                top: 462.0,
                right: 175.0,
                bottom: 488.0,
            },
            &b_sub,
        );
        rt.FillRoundedRectangle(&rrect(178.0, 462.0, 412.0, 488.0, 6.0), &b_inset);
        rt.DrawRoundedRectangle(&rrect(178.0, 462.0, 412.0, 488.0, 6.0), &b_border, 1.0, None);
        let rates = [
            (BTN_RATE_125, "125 Hz", 125u32, 180.0, 256.0),
            (BTN_RATE_250, "250 Hz", 250u32, 257.0, 333.0),
            (BTN_RATE_500, "500 Hz", 500u32, 334.0, 410.0),
        ];
        for (rid, lbl, hz, x0, x1) in rates {
            let r = D2D_RECT_F {
                left: x0,
                top: 464.0,
                right: x1,
                bottom: 486.0,
            };
            let hov = push_hit(&mut st.hits, rid, r);
            if st.cfg.input_rate_hz == hz {
                rt.FillRoundedRectangle(&rrect(x0, 464.0, x1, 486.0, 4.0), &b_gold_soft);
                rt.DrawRoundedRectangle(&rrect(x0, 464.0, x1, 486.0, 4.0), &b_gold, 1.0, None);
                draw_text(&rt, &st.font_btn, lbl, r, &b_gold);
            } else {
                if hov {
                    rt.FillRoundedRectangle(&rrect(x0, 464.0, x1, 486.0, 4.0), &b_btn_hover);
                }
                draw_text(&rt, &st.font_btn, lbl, r, &b_sub);
            }
        }

        draw_text(
            &rt,
            &st.font_body,
            "Smart-Sleep Display (0% idle load)",
            D2D_RECT_F {
                left: 36.0,
                top: 494.0,
                right: 350.0,
                bottom: 518.0,
            },
            &b_sub,
        );
        let sw_sleep = D2D_RECT_F {
            left: 366.0,
            top: 495.0,
            right: 412.0,
            bottom: 517.0,
        };
        let hov_sleep = push_hit(&mut st.hits, BTN_SMART_SLEEP, sw_sleep);
        draw_switch(&rt, sw_sleep, st.cfg.smart_sleep_vdd, hov_sleep, &b_gold, &b_gold_hover, &b_inset, &b_border_hi, &b_dark_txt, &b_sub);

        draw_text(
            &rt,
            &st.font_body,
            "Relative Mouse (Games)",
            D2D_RECT_F {
                left: 36.0,
                top: 524.0,
                right: 350.0,
                bottom: 548.0,
            },
            &b_sub,
        );
        let sw_game = D2D_RECT_F {
            left: 366.0,
            top: 525.0,
            right: 412.0,
            bottom: 547.0,
        };
        let hov_game = push_hit(&mut st.hits, BTN_GAME_MODE, sw_game);
        draw_switch(&rt, sw_game, st.cfg.game_mode_rel, hov_game, &b_gold, &b_gold_hover, &b_inset, &b_border_hi, &b_dark_txt, &b_sub);

        // Right column: Auto-Connect + System & Network
        draw_text(
            &rt,
            &st.font_body,
            "Auto-Connect Paired Devices",
            D2D_RECT_F {
                left: 454.0,
                top: 402.0,
                right: 760.0,
                bottom: 428.0,
            },
            &b_sub,
        );
        let sw_ac = D2D_RECT_F {
            left: 778.0,
            top: 403.0,
            right: 824.0,
            bottom: 427.0,
        };
        let hov_ac = push_hit(&mut st.hits, BTN_AUTO_CONNECT, sw_ac);
        draw_switch(&rt, sw_ac, st.cfg.auto_connect, hov_ac, &b_gold, &b_gold_hover, &b_inset, &b_border_hi, &b_dark_txt, &b_sub);

        draw_text(
            &rt,
            &st.font_body,
            "Start with Windows",
            D2D_RECT_F {
                left: 454.0,
                top: 432.0,
                right: 760.0,
                bottom: 458.0,
            },
            &b_sub,
        );
        let sw_auto = D2D_RECT_F {
            left: 778.0,
            top: 433.0,
            right: 824.0,
            bottom: 457.0,
        };
        let hov_auto = push_hit(&mut st.hits, BTN_AUTOSTART, sw_auto);
        draw_switch(&rt, sw_auto, st.autostart_on, hov_auto, &b_gold, &b_gold_hover, &b_inset, &b_border_hi, &b_dark_txt, &b_sub);

        draw_text(
            &rt,
            &st.font_body,
            "Wi-Fi Scan Shield (anti-jitter)",
            D2D_RECT_F {
                left: 454.0,
                top: 462.0,
                right: 760.0,
                bottom: 488.0,
            },
            &b_sub,
        );
        let sw_wifi = D2D_RECT_F {
            left: 778.0,
            top: 463.0,
            right: 824.0,
            bottom: 487.0,
        };
        let hov_wifi = push_hit(&mut st.hits, BTN_WIFI_SHIELD, sw_wifi);
        draw_switch(&rt, sw_wifi, st.cfg.wifi_shield, hov_wifi, &b_gold, &b_gold_hover, &b_inset, &b_border_hi, &b_dark_txt, &b_sub);

        draw_text(
            &rt,
            &st.font_body,
            "Edge Crossing Barrier",
            D2D_RECT_F {
                left: 454.0,
                top: 492.0,
                right: 680.0,
                bottom: 518.0,
            },
            &b_sub,
        );
        let resist_txt = if st.cfg.edge_resistance_px == 0 {
            "Off".to_string()
        } else {
            format!("{} px", st.cfg.edge_resistance_px)
        };
        draw_button(&mut st.hits, BTN_RESIST, 728.0, 492.0, 824.0, 518.0, &resist_txt, false);

        draw_button(&mut st.hits, BTN_FIREWALL, 454.0, 523.0, 634.0, 550.0, "Configure Firewall", false);
        draw_button(&mut st.hits, BTN_INSTALL_VDD, 644.0, 523.0, 824.0, 550.0, "Virtual Display Driver", false);

        // Footer bar
        if !st.toast.is_empty() {
            let fg = if st.toast_is_ok { &b_gold } else { &b_amber };
            rt.FillRoundedRectangle(&rrect(20.0, 568.0, 646.0, 602.0, 7.0), &b_card);
            rt.DrawRoundedRectangle(&rrect(20.0, 568.0, 646.0, 602.0, 7.0), fg, 1.0, None);
            draw_text(
                &rt,
                &st.font_small,
                &st.toast,
                D2D_RECT_F {
                    left: 34.0,
                    top: 568.0,
                    right: 634.0,
                    bottom: 602.0,
                },
                fg,
            );
        } else {
            draw_text(
                &rt,
                &st.font_small,
                "Shortcuts: Ctrl+Alt+Right (Send Window)  ·  Ctrl+Alt+Space (Toggle Display)  ·  Ctrl+Alt+Shift+R (Release)",
                D2D_RECT_F {
                    left: 22.0,
                    top: 568.0,
                    right: 646.0,
                    bottom: 602.0,
                },
                &b_muted,
            );
        }

        draw_button(&mut st.hits, BTN_SAVE, 666.0, 567.0, LOGICAL_W - 20.0, 603.0, "Save & Apply", true);

        if rt.EndDraw(None, None).is_err() {
            st.rt = None;
            st.icon_bmp = None;
        }
    }
}

fn spawn_async_action(
    hwnd: HWND,
    action: impl FnOnce() -> Result<String, String> + Send + 'static,
    kind: u8,
) {
    let hwnd_raw = hwnd.0 as usize;
    std::thread::spawn(move || {
        let res = action();
        let msg = match res {
            Ok(m) | Err(m) => m,
        };
        if let Ok(mut g) = ASYNC_RESULT.lock() {
            *g = Some((msg, kind));
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut _)),
                WM_APP_ACTION_DONE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    });
}

fn refresh_peers_into_ui() {
    let peers_res = send_ipc_command("GET_PEERS").map(|s| parse_peers_ipc(&s));
    UI_STATE.with(|cell| {
        if let Ok(mut b) = cell.try_borrow_mut()
            && let Some(st) = b.as_mut()
        {
            match peers_res {
                Ok(list) => st.peers = list,
                Err(_) => {
                    let disk = AppConfig::load_or_create();
                    st.peers = peers_from_cfg(&disk);
                }
            }
        }
    });
}

fn run_side_effect(hwnd: HWND, pin_edit: HWND, effect: SideEffect) {
    match effect {
        SideEffect::SetPinText(pin) => {
            unsafe {
                let _ = SetWindowTextW(pin_edit, PCWSTR(wide(&pin).as_ptr()));
            }
            let res = send_ipc_command(&format!("START_PAIR {pin}"));
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    match res {
                        Ok(_) => {
                            st.toast = format!("Listening for peer with PIN {pin}...");
                            st.toast_is_ok = true;
                        }
                        Err(e) => {
                            st.toast = format!("Generated PIN {pin} ({e})");
                            st.toast_is_ok = false;
                        }
                    }
                }
            });
        }
        SideEffect::SaveAndPair { cfg, pin } => {
            let _ = cfg.save_preserving_peers();
            let _ = send_ipc_command("RELOAD_CONFIG");
            std::thread::sleep(std::time::Duration::from_millis(60));
            let res = send_ipc_command(&format!("START_PAIR {pin}"));
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    match res {
                        Ok(_) => {
                            st.toast = format!("Pairing initiated with PIN {pin}!");
                            st.toast_is_ok = true;
                        }
                        Err(e) => {
                            st.toast = e;
                            st.toast_is_ok = false;
                        }
                    }
                }
            });
        }
        SideEffect::SaveConfig(cfg) => {
            let save_res = cfg.save_preserving_peers();
            let (msg, ok) = match save_res {
                Ok(()) => match send_ipc_command("RELOAD_CONFIG") {
                    Ok(_) => ("Settings saved and applied live.".into(), true),
                    Err(_) => ("Settings saved to config.toml.".into(), true),
                },
                Err(e) => (e, false),
            };
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.toast = msg;
                    st.toast_is_ok = ok;
                }
            });
        }
        SideEffect::SetAutoConnect(en) => {
            let flag = if en { "1" } else { "0" };
            let res = send_ipc_command(&format!("SET_AUTO_CONNECT {flag}"));
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    if res.is_err() {
                        let _ = st.cfg.save_preserving_peers();
                    }
                    st.toast = if en {
                        "Auto-Connect enabled — saved devices link automatically.".into()
                    } else {
                        "Auto-Connect disabled — choose a device manually to connect.".into()
                    };
                    st.toast_is_ok = true;
                }
            });
        }
        SideEffect::ConnectPeer(id) => {
            let res = send_ipc_command(&format!("CONNECT_PEER {id}"));
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    match res {
                        Ok(_) => {
                            st.toast = "Connecting to selected device...".into();
                            st.toast_is_ok = true;
                        }
                        Err(e) => {
                            st.toast = e;
                            st.toast_is_ok = false;
                        }
                    }
                }
            });
            refresh_peers_into_ui();
        }
        SideEffect::DisconnectPeer => {
            let _ = send_ipc_command("DISCONNECT");
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.toast = "Disconnected into standby.".into();
                    st.toast_is_ok = true;
                }
            });
            refresh_peers_into_ui();
        }
        SideEffect::ForgetPeer(id) => {
            if send_ipc_command(&format!("FORGET_PEER {id}")).is_err() {
                let mut disk = AppConfig::load_or_create();
                disk.remove_peer(&id);
                let _ = disk.save();
            }
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.cfg.remove_peer(&id);
                    st.toast = "Removed saved device.".into();
                    st.toast_is_ok = true;
                }
            });
            refresh_peers_into_ui();
        }
        SideEffect::ClearPeers => {
            if send_ipc_command("CLEAR_PEERS").is_err() {
                let mut disk = AppConfig::load_or_create();
                disk.paired_peers.clear();
                let _ = disk.save();
            }
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.cfg.paired_peers.clear();
                    st.peers.clear();
                    st.toast = "Cleared all saved devices.".into();
                    st.toast_is_ok = true;
                }
            });
        }
        SideEffect::ToggleAutostart(currently_on) => {
            spawn_async_action(
                hwnd,
                move || {
                    if currently_on {
                        uninstall_autostart_easy()
                    } else {
                        install_autostart_easy()
                    }
                },
                ACTION_AUTOSTART,
            );
        }
        SideEffect::SetupFirewall => {
            spawn_async_action(hwnd, setup_firewall_easy, ACTION_NONE);
        }
        SideEffect::InstallVdd => {
            spawn_async_action(hwnd, install_vdd_easy, ACTION_VDD);
        }
    }
}

fn process_click(
    st: &mut SettingsUiState,
    x: f32,
    y: f32,
    pin_txt: &str,
    ip_txt: &str,
) -> Option<SideEffect> {
    if pt_in(st.client_rect, x, y) {
        st.dragging_client = true;
        st.client_drag_pt = (x, y);
        return None;
    }

    let hit = st.hits.iter().find(|h| pt_in(h.rect, x, y)).map(|h| h.id)?;
    match hit {
        BTN_ROLE_SERVER => {
            st.cfg.role = "server".into();
            None
        }
        BTN_ROLE_CLIENT => {
            st.cfg.role = "client".into();
            None
        }
        BTN_GEN_PIN => {
            let pin = generate_pairing_pin();
            Some(SideEffect::SetPinText(pin))
        }
        BTN_PAIR_NOW => {
            if pin_txt.len() < 4 {
                st.toast = "Enter the 6-digit PIN from your other device first.".into();
                st.toast_is_ok = false;
                None
            } else {
                st.cfg.peer_ip_override = ip_txt.to_string();
                Some(SideEffect::SaveAndPair {
                    cfg: st.cfg.clone(),
                    pin: pin_txt.to_string(),
                })
            }
        }
        BTN_CLEAR_PEERS => Some(SideEffect::ClearPeers),
        BTN_PEER_ACT_0 | BTN_PEER_ACT_1 => {
            let idx = (hit - BTN_PEER_ACT_0) as usize;
            let p = st.peers.get(idx)?;
            if p.state == "connected" {
                Some(SideEffect::DisconnectPeer)
            } else {
                Some(SideEffect::ConnectPeer(p.id.clone()))
            }
        }
        BTN_PEER_DEL_0 | BTN_PEER_DEL_1 => {
            let idx = (hit - BTN_PEER_DEL_0) as usize;
            let p = st.peers.get(idx)?;
            Some(SideEffect::ForgetPeer(p.id.clone()))
        }
        BTN_MODE_SEAMLESS => {
            st.cfg.display_mode = DisplayMode::SeamlessWindow;
            None
        }
        BTN_MODE_MONITOR => {
            st.cfg.display_mode = DisplayMode::ExtendedMonitor;
            None
        }
        BTN_CODEC_AUTO => {
            st.cfg.codec_mode = CodecPreference::AutoHybrid;
            None
        }
        BTN_CODEC_TILE => {
            st.cfg.codec_mode = CodecPreference::DuckTileOnly;
            None
        }
        BTN_CODEC_H264 => {
            st.cfg.codec_mode = CodecPreference::H264Prefer;
            None
        }
        BTN_RATE_125 => {
            st.cfg.input_rate_hz = 125;
            None
        }
        BTN_RATE_250 => {
            st.cfg.input_rate_hz = 250;
            None
        }
        BTN_RATE_500 => {
            st.cfg.input_rate_hz = 500;
            None
        }
        BTN_SMART_SLEEP => {
            st.cfg.smart_sleep_vdd = !st.cfg.smart_sleep_vdd;
            None
        }
        BTN_GAME_MODE => {
            st.cfg.game_mode_rel = !st.cfg.game_mode_rel;
            None
        }
        BTN_AUTO_CONNECT => {
            st.cfg.auto_connect = !st.cfg.auto_connect;
            Some(SideEffect::SetAutoConnect(st.cfg.auto_connect))
        }
        BTN_AUTOSTART => {
            if st.busy_action {
                return None;
            }
            st.busy_action = true;
            st.toast = "Updating startup configuration (check UAC prompt)...".into();
            st.toast_is_ok = true;
            Some(SideEffect::ToggleAutostart(st.autostart_on))
        }
        BTN_WIFI_SHIELD => {
            st.cfg.wifi_shield = !st.cfg.wifi_shield;
            None
        }
        BTN_RESIST => {
            st.cfg.edge_resistance_px = match st.cfg.edge_resistance_px {
                0 => 4,
                4 => 8,
                8 => 16,
                _ => 0,
            };
            None
        }
        BTN_FIREWALL => {
            if st.busy_action {
                return None;
            }
            st.busy_action = true;
            st.toast = "Configuring firewall rules (check UAC prompt)...".into();
            st.toast_is_ok = true;
            Some(SideEffect::SetupFirewall)
        }
        BTN_INSTALL_VDD => {
            if st.cfg.is_client() {
                st.toast = "Virtual Display Driver is only needed on the Server PC.".into();
                st.toast_is_ok = false;
                return None;
            }
            if st.busy_action {
                return None;
            }
            st.busy_action = true;
            st.toast = "Installing MttVDD Virtual Display Driver (check UAC prompt)...".into();
            st.toast_is_ok = true;
            Some(SideEffect::InstallVdd)
        }
        BTN_SAVE => {
            st.cfg.peer_ip_override = ip_txt.to_string();
            Some(SideEffect::SaveConfig(st.cfg.clone()))
        }
        _ => None,
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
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
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.dpi = new_dpi.max(96);
                    st.scale = st.dpi as f32 / 96.0;
                    if let Some(rt) = &st.rt {
                        unsafe {
                            rt.SetDpi(st.dpi as f32, st.dpi as f32);
                        }
                    }
                    layout_child_edits(st);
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
        WM_TIMER if wparam.0 == TIMER_STATUS => {
            let status_res = send_ipc_command("GET_STATUS");
            let peers_res = send_ipc_command("GET_PEERS").map(|s| parse_peers_ipc(&s));
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    if let Ok(line) = status_res {
                        st.status_line = line;
                    }
                    if let Ok(list) = peers_res {
                        st.peers = list;
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_ACTION_DONE => {
            let res = ASYNC_RESULT.lock().ok().and_then(|mut g| g.take());
            let auto_now = is_autostart_enabled();
            let pref = UI_STATE
                .with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|b| b.as_ref().map(|s| s.cfg.preferred_virtual_monitor.clone()))
                })
                .unwrap_or_default();
            let new_vdd_label = detect_vdd_label(&pref);
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.busy_action = false;
                    if let Some((txt, kind)) = res {
                        st.toast = txt;
                        st.toast_is_ok = !st.toast.contains("cancelled") && !st.toast.contains("failed");
                        if kind == ACTION_AUTOSTART {
                            st.autostart_on = auto_now;
                            st.cfg.auto_start = auto_now;
                            let _ = st.cfg.save_preserving_peers();
                        } else if kind == ACTION_VDD {
                            st.vdd_label = new_vdd_label;
                        }
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
            unsafe {
                SetTextColor(hdc, COLORREF(0x00F6_F4F3));
                SetBkColor(hdc, COLORREF(0x0017_110F));
            }
            LRESULT(EDIT_BG_BRUSH.load(Ordering::Acquire) as isize)
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            let (is_hand, is_drag, in_client) = UI_STATE
                .with(|cell| {
                    cell.try_borrow().ok().and_then(|b| {
                        b.as_ref().map(|st| {
                            let x = pt.x as f32 / st.scale;
                            let y = pt.y as f32 / st.scale;
                            let in_c = x >= 0.0 && y >= 0.0 && x <= LOGICAL_W && y <= LOGICAL_H;
                            let drag = pt_in(st.client_rect, x, y);
                            let hand = st.hits.iter().any(|h| pt_in(h.rect, x, y));
                            (hand, drag, in_c)
                        })
                    })
                })
                .unwrap_or((false, false, false));
            if in_client && (is_drag || is_hand) {
                let cid = if is_drag { IDC_SIZEALL } else { IDC_HAND };
                unsafe {
                    let cur: HCURSOR = LoadCursorW(None, cid).unwrap_or_default();
                    SetCursor(Some(cur));
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONDOWN => {
            let (pin_hwnd, ip_hwnd) = UI_STATE
                .with(|c| c.try_borrow().ok().and_then(|b| b.as_ref().map(|s| (s.pin_edit, s.ip_edit))))
                .unwrap_or_default();
            let pin_txt = read_hwnd_text(pin_hwnd);
            let ip_txt = read_hwnd_text(ip_hwnd);

            let mut need_capture = false;
            let effect = UI_STATE.with(|cell| {
                let Ok(mut b) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = b.as_mut()?;
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / st.scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.scale;
                let eff = process_click(st, x, y, &pin_txt, &ip_txt);
                need_capture = st.dragging_client;
                eff
            });
            if need_capture {
                unsafe {
                    SetCapture(hwnd);
                }
            }
            if let Some(eff) = effect {
                run_side_effect(hwnd, pin_hwnd, eff);
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut need_track = false;
            let mut need_repaint = false;
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    let x = (lparam.0 & 0xFFFF) as i16 as f32 / st.scale;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.scale;
                    if !st.tracking_leave {
                        st.tracking_leave = true;
                        need_track = true;
                    }
                    if st.dragging_client {
                        st.client_drag_pt = (x, y);
                        need_repaint = true;
                    } else {
                        let new_hover = st.hits.iter().find(|h| pt_in(h.rect, x, y)).map(|h| h.id);
                        let new_tile = pt_in(st.client_rect, x, y);
                        if new_hover != st.hover_id || new_tile != st.hover_client_tile {
                            st.hover_id = new_hover;
                            st.hover_client_tile = new_tile;
                            need_repaint = true;
                        }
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
            let mut need_repaint = false;
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.tracking_leave = false;
                    if st.hover_id.is_some() || st.hover_client_tile {
                        st.hover_id = None;
                        st.hover_client_tile = false;
                        need_repaint = true;
                    }
                }
            });
            if need_repaint {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut was_dragging = false;
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                    && st.dragging_client
                {
                    was_dragging = true;
                    st.dragging_client = false;
                    let x = (lparam.0 & 0xFFFF) as i16 as f32 / st.scale;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.scale;
                    let dx = x - 221.0;
                    let dy = y - 222.0;
                    if dx.abs() >= dy.abs() {
                        st.cfg.client_edge = if dx >= 0.0 {
                            MonitorEdge::Right
                        } else {
                            MonitorEdge::Left
                        };
                        st.cfg.vertical_offset_px = ((dy * 12.0) as i32).clamp(-350, 350);
                    } else {
                        st.cfg.client_edge = if dy >= 0.0 {
                            MonitorEdge::Bottom
                        } else {
                            MonitorEdge::Top
                        };
                        st.cfg.vertical_offset_px = 0;
                    }
                }
            });
            if was_dragging {
                unsafe {
                    let _ = ReleaseCapture();
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = unsafe { BeginPaint(hwnd, &mut ps) };
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    render_ui(st);
                }
            });
            unsafe {
                let _ = EndPaint(hwnd, &ps);
                let _ = ValidateRect(Some(hwnd), None);
            }
            LRESULT(0)
        }
        WM_COMMAND => LRESULT(0),
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
