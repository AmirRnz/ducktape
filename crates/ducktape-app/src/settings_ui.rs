use crate::config::AppConfig;
use crate::os_setup::{
    install_autostart_easy, is_autostart_enabled, send_ipc_command, setup_firewall_easy,
    uninstall_autostart_easy,
};
use ducktape_crypto::generate_pairing_pin;
use ducktape_protocol::MonitorEdge;
use ducktape_video::CodecPreference;
use ducktape_video::vdd::pick_primary_and_virtual;
use std::cell::RefCell;
use std::os::windows::process::CommandExt;
use std::process::Command;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget,
    ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWriteCreateFactory,
    IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, EndPaint, HBRUSH, InvalidateRect, PAINTSTRUCT, SetBkColor,
    SetTextColor,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, DrawIconEx, ES_CENTER,
    GetClientRect, GetMessageW, GetWindowTextW, HICON, IDC_ARROW, IMAGE_ICON, LR_DEFAULTSIZE,
    LR_SHARED, LoadCursorW, LoadImageW, PostQuitMessage, RegisterClassW, SW_SHOW, SetTimer,
    SetWindowTextW, ShowWindow, TranslateMessage, WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SIZE, WM_TIMER, WNDCLASSW,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
    WS_VISIBLE,
};
use windows::core::PCWSTR;

const IDC_PIN_EDIT: usize = 201;
const IDC_IP_EDIT: usize = 202;
const TIMER_STATUS: usize = 10;

const WIN_W: i32 = 820;
const WIN_H: i32 = 640;

#[derive(Clone, Copy)]
struct HitZone {
    id: u32,
    rect: D2D_RECT_F,
}

const BTN_ROLE: u32 = 1;
const BTN_GEN_PIN: u32 = 2;
const BTN_PAIR_NOW: u32 = 3;
const BTN_CODEC: u32 = 4;
const BTN_SMART_SLEEP: u32 = 5;
const BTN_RATE: u32 = 6;
const BTN_GAME_MODE: u32 = 7;
const BTN_WIFI_SHIELD: u32 = 8;
const BTN_RESIST: u32 = 9;
const BTN_AUTOSTART: u32 = 10;
const BTN_FIREWALL: u32 = 11;
const BTN_INSTALL_VDD: u32 = 12;
const BTN_SAVE: u32 = 13;

struct SettingsUiState {
    hwnd: HWND,
    pin_edit: HWND,
    ip_edit: HWND,
    icon: HICON,
    edit_bg_brush: HBRUSH,
    cfg: AppConfig,
    fingerprint: String,
    vdd_label: String,
    autostart_on: bool,
    status_line: String,
    toast: String,
    dragging_laptop: bool,
    laptop_drag_pt: (f32, f32),
    laptop_rect: D2D_RECT_F,
    hits: Vec<HitZone>,
    d2d_factory: ID2D1Factory,
    _dw_factory: IDWriteFactory,
    rt: Option<ID2D1HwndRenderTarget>,
    font_title: IDWriteTextFormat,
    font_body: IDWriteTextFormat,
    font_small: IDWriteTextFormat,
    font_center: IDWriteTextFormat,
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

pub fn run_settings_window() {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let cfg = AppConfig::load_or_create();
    let fingerprint = cfg.identity().fingerprint();
    let (_, vmon) = pick_primary_and_virtual(Some(&cfg.preferred_virtual_monitor));
    let vdd_label = match vmon {
        Some(m) => format!("Active: {} ({}x{})", m.device_string, m.width, m.height),
        None => "None detected (Zero-Driver Window Teleport active)".into(),
    };
    let autostart_on = is_autostart_enabled();

    let d2d_factory: ID2D1Factory =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
            .expect("D2D1CreateFactory");
    let dw_factory: IDWriteFactory =
        unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.expect("DWriteCreateFactory");

    let make_fmt = |sz: f32, bold: bool, align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT| -> IDWriteTextFormat {
        unsafe {
            let f = dw_factory
                .CreateTextFormat(
                    PCWSTR(wide("Segoe UI").as_ptr()),
                    None,
                    if bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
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

    let font_title = make_fmt(20.0, true, DWRITE_TEXT_ALIGNMENT_LEADING);
    let font_body = make_fmt(13.5, false, DWRITE_TEXT_ALIGNMENT_LEADING);
    let font_small = make_fmt(11.5, false, DWRITE_TEXT_ALIGNMENT_LEADING);
    let font_center = make_fmt(13.0, true, DWRITE_TEXT_ALIGNMENT_CENTER);

    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let icon = unsafe {
        LoadImageW(
            Some(hinst.into()),
            PCWSTR(1usize as *const u16),
            IMAGE_ICON,
            40,
            40,
            LR_DEFAULTSIZE | LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    };

    let cls = wide("DuckTapeSettingsWnd");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(settings_wnd_proc),
        hInstance: hinst.into(),
        hIcon: icon,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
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
            PCWSTR(wide("DuckTape — Settings & Monitor Layout").as_ptr()),
            style,
            140,
            90,
            WIN_W,
            WIN_H,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("settings hwnd")
    };

    let edit_cls = wide("EDIT");
    let pin_edit = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(edit_cls.as_ptr()),
            PCWSTR(wide("").as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_BORDER | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_CENTER as u32),
            440,
            174,
            115,
            26,
            Some(hwnd),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(IDC_PIN_EDIT as *mut _)),
            Some(hinst.into()),
            None,
        )
        .unwrap()
    };
    let ip_edit = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(edit_cls.as_ptr()),
            PCWSTR(wide(&cfg.peer_ip_override).as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_BORDER | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_CENTER as u32),
            440,
            240,
            170,
            26,
            Some(hwnd),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(IDC_IP_EDIT as *mut _)),
            Some(hinst.into()),
            None,
        )
        .unwrap()
    };

    let edit_bg_brush = unsafe { CreateSolidBrush(COLORREF(0x002B_241F)) };

    let status_line = send_ipc_command("GET_STATUS")
        .unwrap_or_else(|_| "linked=0|status=Daemon idle/offline".into());

    UI_STATE.with(|cell| {
        *cell.borrow_mut() = Some(SettingsUiState {
            hwnd,
            pin_edit,
            ip_edit,
            icon,
            edit_bg_brush,
            cfg,
            fingerprint,
            vdd_label,
            autostart_on,
            status_line,
            toast: String::new(),
            dragging_laptop: false,
            laptop_drag_pt: (0.0, 0.0),
            laptop_rect: D2D_RECT_F::default(),
            hits: Vec::with_capacity(16),
            d2d_factory,
            _dw_factory: dw_factory,
            rt: None,
            font_title,
            font_body,
            font_small,
            font_center,
        });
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
        *cell.borrow_mut() = None;
    });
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
            windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP,
            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

fn render_ui(st: &mut SettingsUiState) {
    let Some(rt) = ensure_render_target(st) else {
        return;
    };
    st.hits.clear();

    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(st.hwnd, &mut rc);
    }
    let w = (rc.right - rc.left) as f32;
    let h = (rc.bottom - rc.top) as f32;

    unsafe {
        rt.BeginDraw();
        rt.Clear(Some(&color(18, 21, 28, 1.0)));

        let b_card = rt
            .CreateSolidColorBrush(&color(27, 32, 42, 1.0), None)
            .unwrap();
        let b_border = rt
            .CreateSolidColorBrush(&color(55, 65, 81, 1.0), None)
            .unwrap();
        let b_yellow = rt
            .CreateSolidColorBrush(&color(255, 210, 43, 1.0), None)
            .unwrap();
        let b_silver = rt
            .CreateSolidColorBrush(&color(154, 166, 178, 1.0), None)
            .unwrap();
        let b_text = rt
            .CreateSolidColorBrush(&color(240, 244, 248, 1.0), None)
            .unwrap();
        let b_muted = rt
            .CreateSolidColorBrush(&color(148, 163, 184, 1.0), None)
            .unwrap();
        let b_green = rt
            .CreateSolidColorBrush(&color(34, 197, 94, 1.0), None)
            .unwrap();
        let b_dark_txt = rt
            .CreateSolidColorBrush(&color(18, 21, 28, 1.0), None)
            .unwrap();
        let b_btn = rt
            .CreateSolidColorBrush(&color(42, 50, 65, 1.0), None)
            .unwrap();

        // Header bar
        rt.FillRoundedRectangle(&rrect(16.0, 12.0, w - 16.0, 74.0, 10.0), &b_card);
        draw_text(
            &rt,
            &st.font_title,
            "DuckTape",
            D2D_RECT_F {
                left: 76.0,
                top: 16.0,
                right: 260.0,
                bottom: 46.0,
            },
            &b_yellow,
        );
        draw_text(
            &rt,
            &st.font_small,
            &format!("ID: {}  |  Ultra-Low-Latency KVM & Smart Second Monitor", st.fingerprint),
            D2D_RECT_F {
                left: 76.0,
                top: 44.0,
                right: 520.0,
                bottom: 68.0,
            },
            &b_silver,
        );

        let linked = parse_status(&st.status_line, "linked") == "1";
        let badge_brush = if linked { &b_green } else { &b_yellow };
        let badge_rect = rrect(w - 245.0, 24.0, w - 28.0, 62.0, 8.0);
        rt.DrawRoundedRectangle(&badge_rect, badge_brush, 1.5, None);
        let badge_txt = if linked {
            let rtt = parse_status(&st.status_line, "rtt_us")
                .parse::<f32>()
                .unwrap_or(0.0)
                / 1000.0;
            let peer = parse_status(&st.status_line, "peer");
            let codec = parse_status(&st.status_line, "codec");
            format!("LINKED: {peer} ({rtt:.1}ms · {codec})")
        } else {
            "SEARCHING FOR PEER...".into()
        };
        draw_text(&rt, &st.font_small, &badge_txt, badge_rect.rect, badge_brush);

        // Left card: Interactive Monitor Arrangement Canvas
        rt.FillRoundedRectangle(&rrect(16.0, 88.0, 405.0, 355.0, 10.0), &b_card);
        draw_text(
            &rt,
            &st.font_body,
            "Monitor Layout (Drag Laptop around PC)",
            D2D_RECT_F {
                left: 30.0,
                top: 94.0,
                right: 390.0,
                bottom: 122.0,
            },
            &b_text,
        );

        let pc_rect = D2D_RECT_F {
            left: 150.0,
            top: 175.0,
            right: 270.0,
            bottom: 245.0,
        };
        rt.FillRoundedRectangle(
            &rrect(pc_rect.left, pc_rect.top, pc_rect.right, pc_rect.bottom, 6.0),
            &b_btn,
        );
        rt.DrawRoundedRectangle(
            &rrect(pc_rect.left, pc_rect.top, pc_rect.right, pc_rect.bottom, 6.0),
            &b_silver,
            1.5,
            None,
        );
        draw_text(&rt, &st.font_center, "PC\n(Win 11)", pc_rect, &b_text);

        let lap_rect = if st.dragging_laptop {
            D2D_RECT_F {
                left: st.laptop_drag_pt.0 - 44.0,
                top: st.laptop_drag_pt.1 - 28.0,
                right: st.laptop_drag_pt.0 + 44.0,
                bottom: st.laptop_drag_pt.1 + 28.0,
            }
        } else {
            let off_y = (st.cfg.vertical_offset_px as f32 * 0.1).clamp(-35.0, 35.0);
            match st.cfg.laptop_edge {
                MonitorEdge::Right => D2D_RECT_F {
                    left: pc_rect.right + 10.0,
                    top: pc_rect.top + 8.0 + off_y,
                    right: pc_rect.right + 98.0,
                    bottom: pc_rect.top + 64.0 + off_y,
                },
                MonitorEdge::Left => D2D_RECT_F {
                    left: pc_rect.left - 98.0,
                    top: pc_rect.top + 8.0 + off_y,
                    right: pc_rect.left - 10.0,
                    bottom: pc_rect.top + 64.0 + off_y,
                },
                MonitorEdge::Top => D2D_RECT_F {
                    left: pc_rect.left + 16.0,
                    top: pc_rect.top - 64.0,
                    right: pc_rect.left + 104.0,
                    bottom: pc_rect.top - 8.0,
                },
                MonitorEdge::Bottom => D2D_RECT_F {
                    left: pc_rect.left + 16.0,
                    top: pc_rect.bottom + 8.0,
                    right: pc_rect.left + 104.0,
                    bottom: pc_rect.bottom + 64.0,
                },
            }
        };
        st.laptop_rect = lap_rect;
        rt.FillRoundedRectangle(
            &rrect(lap_rect.left, lap_rect.top, lap_rect.right, lap_rect.bottom, 6.0),
            &b_yellow,
        );
        draw_text(&rt, &st.font_center, "Laptop\n(Win 10)", lap_rect, &b_dark_txt);

        draw_text(
            &rt,
            &st.font_small,
            &format!(
                "Edge: {:?}   |   Vertical Offset: {} px   |   Corner Deadzone: {} px",
                st.cfg.laptop_edge, st.cfg.vertical_offset_px, st.cfg.corner_deadzone_px
            ),
            D2D_RECT_F {
                left: 26.0,
                top: 320.0,
                right: 396.0,
                bottom: 348.0,
            },
            &b_muted,
        );

        // Right card: Role, Pairing & Peer IP
        rt.FillRoundedRectangle(&rrect(420.0, 88.0, w - 16.0, 355.0, 10.0), &b_card);
        draw_text(
            &rt,
            &st.font_body,
            "Device Role & Zero-Friction Pairing",
            D2D_RECT_F {
                left: 436.0,
                top: 94.0,
                right: w - 30.0,
                bottom: 122.0,
            },
            &b_text,
        );

        let mut add_btn = |id: u32, l: f32, t: f32, r: f32, b: f32, label: &str, highlight: bool| {
            let rr = rrect(l, t, r, b, 6.0);
            rt.FillRoundedRectangle(&rr, if highlight { &b_yellow } else { &b_btn });
            rt.DrawRoundedRectangle(&rr, &b_border, 1.0, None);
            draw_text(
                &rt,
                &st.font_center,
                label,
                rr.rect,
                if highlight { &b_dark_txt } else { &b_text },
            );
            st.hits.push(HitZone { id, rect: rr.rect });
        };

        let role_label = if st.cfg.role == "laptop_client" {
            "Role: Laptop Client (Win10)"
        } else {
            "Role: PC Host (Win11)"
        };
        add_btn(BTN_ROLE, 438.0, 128.0, w - 34.0, 160.0, role_label, false);

        draw_text(
            &rt,
            &st.font_small,
            "Pairing PIN:",
            D2D_RECT_F {
                left: 438.0,
                top: 162.0,
                right: 540.0,
                bottom: 175.0,
            },
            &b_muted,
        );
        add_btn(BTN_GEN_PIN, 566.0, 173.0, 672.0, 202.0, "Generate", false);
        add_btn(BTN_PAIR_NOW, 680.0, 173.0, w - 34.0, 202.0, "Pair!", true);

        draw_text(
            &rt,
            &st.font_small,
            "Manual Peer IP (optional fallback if router blocks broadcast):",
            D2D_RECT_F {
                left: 438.0,
                top: 215.0,
                right: w - 34.0,
                bottom: 238.0,
            },
            &b_muted,
        );
        draw_text(
            &rt,
            &st.font_small,
            &format!("Paired Devices: {}", st.cfg.paired_peers.len()),
            D2D_RECT_F {
                left: 438.0,
                top: 278.0,
                right: w - 34.0,
                bottom: 302.0,
            },
            &b_silver,
        );
        draw_text(
            &rt,
            &st.font_small,
            "Hotkeys: Ctrl+Alt+Right (Teleport) | Ctrl+Alt+Space (Peek Win10)",
            D2D_RECT_F {
                left: 438.0,
                top: 306.0,
                right: w - 34.0,
                bottom: 344.0,
            },
            &b_muted,
        );

        // Bottom Card: Window Projection & Performance Optimization
        rt.FillRoundedRectangle(&rrect(16.0, 368.0, w - 16.0, 535.0, 10.0), &b_card);
        draw_text(
            &rt,
            &st.font_body,
            &format!("Virtual Second Monitor: {}", st.vdd_label),
            D2D_RECT_F {
                left: 30.0,
                top: 374.0,
                right: w - 210.0,
                bottom: 402.0,
            },
            &b_text,
        );
        add_btn(BTN_INSTALL_VDD, w - 196.0, 374.0, w - 32.0, 404.0, "Install Virtual Display", false);

        let codec_txt = match st.cfg.codec_mode {
            CodecPreference::AutoHybrid => "Codec: Auto Hybrid",
            CodecPreference::DuckTileOnly => "Codec: DuckTile 4:4:4",
            CodecPreference::H264Prefer => "Codec: H.264 HW",
        };
        add_btn(BTN_CODEC, 30.0, 414.0, 210.0, 446.0, codec_txt, false);
        add_btn(
            BTN_SMART_SLEEP,
            222.0,
            414.0,
            406.0,
            446.0,
            if st.cfg.smart_sleep_vdd { "Smart-Sleep: ON (0%)" } else { "Smart-Sleep: OFF" },
            st.cfg.smart_sleep_vdd,
        );
        add_btn(
            BTN_RATE,
            418.0,
            414.0,
            586.0,
            446.0,
            &format!("Mouse Rate: {} Hz", st.cfg.input_rate_hz),
            false,
        );
        add_btn(
            BTN_GAME_MODE,
            598.0,
            414.0,
            w - 32.0,
            446.0,
            if st.cfg.game_mode_rel { "Game Mode: Relative" } else { "Desktop Mode: Exact" },
            st.cfg.game_mode_rel,
        );

        add_btn(
            BTN_WIFI_SHIELD,
            30.0,
            458.0,
            210.0,
            490.0,
            if st.cfg.wifi_shield { "Wi-Fi Scan Shield: ON" } else { "Wi-Fi Scan Shield: OFF" },
            st.cfg.wifi_shield,
        );
        add_btn(
            BTN_RESIST,
            222.0,
            458.0,
            406.0,
            490.0,
            &format!("Edge Push: {} px", st.cfg.edge_resistance_px),
            false,
        );
        add_btn(
            BTN_AUTOSTART,
            418.0,
            458.0,
            596.0,
            490.0,
            if st.autostart_on { "Auto-Start: ON" } else { "Auto-Start: OFF" },
            st.autostart_on,
        );
        add_btn(BTN_FIREWALL, 608.0, 458.0, w - 32.0, 490.0, "Setup Firewall", false);

        if !st.toast.is_empty() {
            draw_text(
                &rt,
                &st.font_small,
                &st.toast,
                D2D_RECT_F {
                    left: 30.0,
                    top: 500.0,
                    right: w - 32.0,
                    bottom: 528.0,
                },
                &b_yellow,
            );
        }

        // Footer Save & Apply
        add_btn(BTN_SAVE, w - 210.0, h - 54.0, w - 16.0, h - 14.0, "Save & Apply", true);

        if rt.EndDraw(None, None).is_err() {
            st.rt = None;
        }
    }
}

fn handle_click(st: &mut SettingsUiState, x: f32, y: f32) {
    if pt_in(st.laptop_rect, x, y) {
        st.dragging_laptop = true;
        st.laptop_drag_pt = (x, y);
        unsafe {
            SetCapture(st.hwnd);
        }
        return;
    }

    let hit = st.hits.iter().find(|h| pt_in(h.rect, x, y)).map(|h| h.id);
    let Some(id) = hit else { return };

    match id {
        BTN_ROLE => {
            st.cfg.role = if st.cfg.role == "pc_host" {
                "laptop_client".into()
            } else {
                "pc_host".into()
            };
        }
        BTN_GEN_PIN => {
            let pin = generate_pairing_pin();
            unsafe {
                let _ = SetWindowTextW(st.pin_edit, PCWSTR(wide(&pin).as_ptr()));
            }
            let res = send_ipc_command(&format!("START_PAIR {pin}"));
            st.toast = match res {
                Ok(_) => format!("Waiting for peer using PIN {pin}..."),
                Err(e) => format!("Generated PIN {pin} ({e})"),
            };
        }
        BTN_PAIR_NOW => {
            let pin = read_hwnd_text(st.pin_edit);
            if pin.len() < 4 {
                st.toast = "Enter the 6-digit PIN from your other device first.".into();
            } else {
                st.cfg.peer_ip_override = read_hwnd_text(st.ip_edit);
                let _ = st.cfg.save();
                let _ = send_ipc_command("RELOAD_CONFIG");
                std::thread::sleep(std::time::Duration::from_millis(80));
                st.toast = match send_ipc_command(&format!("START_PAIR {pin}")) {
                    Ok(_) => format!("Pairing initiated with PIN {pin}!"),
                    Err(e) => e,
                };
            }
        }
        BTN_CODEC => {
            st.cfg.codec_mode = match st.cfg.codec_mode {
                CodecPreference::AutoHybrid => CodecPreference::DuckTileOnly,
                CodecPreference::DuckTileOnly => CodecPreference::H264Prefer,
                CodecPreference::H264Prefer => CodecPreference::AutoHybrid,
            };
        }
        BTN_SMART_SLEEP => st.cfg.smart_sleep_vdd = !st.cfg.smart_sleep_vdd,
        BTN_RATE => {
            st.cfg.input_rate_hz = match st.cfg.input_rate_hz {
                125 => 250,
                250 => 500,
                _ => 125,
            };
        }
        BTN_GAME_MODE => st.cfg.game_mode_rel = !st.cfg.game_mode_rel,
        BTN_WIFI_SHIELD => st.cfg.wifi_shield = !st.cfg.wifi_shield,
        BTN_RESIST => {
            st.cfg.edge_resistance_px = match st.cfg.edge_resistance_px {
                0 => 4,
                4 => 8,
                8 => 16,
                _ => 0,
            };
        }
        BTN_AUTOSTART => {
            let r = if st.autostart_on {
                uninstall_autostart_easy()
            } else {
                install_autostart_easy()
            };
            st.autostart_on = is_autostart_enabled();
            st.cfg.auto_start = st.autostart_on;
            st.toast = r.unwrap_or_else(|e| e);
        }
        BTN_FIREWALL => {
            st.toast = setup_firewall_easy().unwrap_or_else(|e| e);
        }
        BTN_INSTALL_VDD => {
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                let script = dir.join("scripts").join("install-vdd.ps1");
                let _ = Command::new("powershell.exe")
                    .creation_flags(0x0000_0010)
                    .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                    .arg(script)
                    .spawn();
            }
            st.toast = "Launched Virtual Display Driver installer...".into();
        }
        BTN_SAVE => {
            st.cfg.peer_ip_override = read_hwnd_text(st.ip_edit);
            match st.cfg.save() {
                Ok(()) => {
                    let ipc = send_ipc_command("RELOAD_CONFIG");
                    st.toast = match ipc {
                        Ok(_) => "Settings saved & applied live to DuckTape!".into(),
                        Err(_) => "Settings saved to config.toml.".into(),
                    };
                }
                Err(e) => st.toast = e,
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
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
        WM_TIMER if wparam.0 == TIMER_STATUS => {
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    if let Ok(s) = send_ipc_command("GET_STATUS") {
                        st.status_line = s;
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
                SetTextColor(hdc, COLORREF(0x00F0_F4F8));
                SetBkColor(hdc, COLORREF(0x002B_241F));
            }
            let br = UI_STATE.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|s| s.edit_bg_brush.0 as isize)
                    .unwrap_or(0)
            });
            LRESULT(br)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    handle_click(st, x, y);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                    && st.dragging_laptop
                {
                    st.laptop_drag_pt = (x.clamp(40.0, 380.0), y.clamp(120.0, 315.0));
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                    && st.dragging_laptop
                {
                    st.dragging_laptop = false;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    // Snap relative to PC monitor center (210, 210)
                    let dx = x - 210.0;
                    let dy = y - 210.0;
                    if dx.abs() >= dy.abs() {
                        st.cfg.laptop_edge = if dx >= 0.0 {
                            MonitorEdge::Right
                        } else {
                            MonitorEdge::Left
                        };
                        st.cfg.vertical_offset_px = ((dy * 10.0) as i32).clamp(-350, 350);
                    } else {
                        st.cfg.laptop_edge = if dy >= 0.0 {
                            MonitorEdge::Bottom
                        } else {
                            MonitorEdge::Top
                        };
                        st.cfg.vertical_offset_px = 0;
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            UI_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    render_ui(st);
                    if !st.icon.is_invalid() {
                        unsafe {
                            let _ = DrawIconEx(hdc, 28, 22, st.icon, 40, 40, 0, None, windows::Win32::UI::WindowsAndMessaging::DI_NORMAL);
                        }
                    }
                }
            });
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_COMMAND => LRESULT(0),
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
