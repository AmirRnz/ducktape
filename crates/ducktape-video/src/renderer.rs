use ducktape_protocol::{
    KEY_FLAG_EXTENDED, KEY_FLAG_USE_VK, RWIN_INPUT_BTN_DOWN, RWIN_INPUT_BTN_UP,
    RWIN_INPUT_FOCUS_LOST, RWIN_INPUT_HWHEEL, RWIN_INPUT_KEY_DOWN, RWIN_INPUT_KEY_UP,
    RWIN_INPUT_MOVE, RWIN_INPUT_WHEEL,
};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    D2DERR_RECREATE_TARGET, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory,
    ID2D1HwndRenderTarget,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HALFTONE, InvalidateRect, SRCCOPY,
    ScreenToClient, SetStretchBltMode, StretchDIBits,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, VK_F4, VK_LWIN, VK_NUMLOCK, VK_PAUSE, VK_RWIN,
    VK_SHIFT, VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GWL_STYLE,
    HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, IsWindowVisible, LoadCursorW, MSG, PeekMessageW,
    PM_REMOVE, RegisterClassW, SPI_GETWORKAREA, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetCursor,
    SetWindowLongW, SetWindowPos, SetWindowTextW, ShowWindow, SystemParametersInfoW,
    TranslateMessage, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_ENTERSIZEMOVE, WM_ERASEBKGND,
    WM_EXITSIZEMOVE, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW, WS_POPUP,
};
use windows::core::PCWSTR;

const WM_DUCK_PRESENT: u32 = WM_APP + 60;
const SIZE_RESTORED_U: usize = 0;
const SIZE_MAXIMIZED_U: usize = 2;

#[derive(Clone, Debug)]
pub enum ViewerEvent {
    Input {
        kind: u8,
        x: i32,
        y: i32,
        param1: u16,
        param2: u8,
    },
    Resized {
        width: u16,
        height: u16,
    },
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenterTier {
    Direct2dHardware,
    GdiFallback,
}

struct SharedCanvas {
    width: u16,
    height: u16,
    bgra: Vec<u8>,
}

struct ViewerSharedState {
    tx: Sender<ViewerEvent>,
    interactive: bool,
    frame_w: u16,
    frame_h: u16,
    in_sizemove: bool,
    buttons_down: u8,
    last_move_sent: Instant,
    canvas: Option<SharedCanvas>,
}

thread_local! {
    static VIEWER_STATE: RefCell<Option<ViewerSharedState>> = const { RefCell::new(None) };
}

pub struct ProjectionViewer {
    hwnd: HWND,
    tier: PresenterTier,
    d2d_factory: Option<ID2D1Factory>,
    d2d_rt: Option<ID2D1HwndRenderTarget>,
    d2d_bmp: Option<ID2D1Bitmap>,
    rt_w: u32,
    rt_h: u32,
    bmp_w: u16,
    bmp_h: u16,
    borderless: bool,
    target_rect: RECT,
    last_content_w: u16,
    last_content_h: u16,
    temp_bgra: Vec<u8>,
}

impl ProjectionViewer {
    pub fn create(
        target_rect: RECT,
        _flip_discard_safe: bool,
    ) -> Result<(Self, Receiver<ViewerEvent>), String> {
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let cls_name: Vec<u16> = "DuckTapeViewerWnd\0".encode_utf16().collect();
        let title: Vec<u16> = "DuckTape — Second Monitor\0".encode_utf16().collect();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(viewer_wnd_proc),
            hInstance: hinst.into(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: PCWSTR(cls_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }

        let w = (target_rect.right - target_rect.left).max(320);
        let h = (target_rect.bottom - target_rect.top).max(240);
        let (tx, rx) = mpsc::channel();
        VIEWER_STATE.with(|cell| {
            *cell.borrow_mut() = Some(ViewerSharedState {
                tx,
                interactive: false,
                frame_w: w as u16,
                frame_h: h as u16,
                in_sizemove: false,
                buttons_down: 0,
                last_move_sent: Instant::now() - Duration::from_secs(1),
                canvas: None,
            });
        });

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                PCWSTR(cls_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                target_rect.left,
                target_rect.top,
                w,
                h,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .map_err(|e| format!("CreateWindowExW viewer: {e}"))?
        };

        let d2d_factory = unsafe {
            D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()
        };
        let tier = if d2d_factory.is_some() {
            PresenterTier::Direct2dHardware
        } else {
            PresenterTier::GdiFallback
        };

        Ok((
            Self {
                hwnd,
                tier,
                d2d_factory,
                d2d_rt: None,
                d2d_bmp: None,
                rt_w: 0,
                rt_h: 0,
                bmp_w: 0,
                bmp_h: 0,
                borderless: true,
                target_rect,
                last_content_w: 0,
                last_content_h: 0,
                temp_bgra: Vec::new(),
            },
            rx,
        ))
    }

    pub fn tier(&self) -> PresenterTier {
        self.tier
    }

    pub fn configure_window(
        &mut self,
        borderless: bool,
        content_w: u16,
        content_h: u16,
        title: &str,
    ) {
        let interactive = !borderless;
        VIEWER_STATE.with(|cell| {
            if let Ok(mut b) = cell.try_borrow_mut()
                && let Some(st) = b.as_mut()
            {
                st.interactive = interactive;
                if content_w > 0 && content_h > 0 {
                    st.frame_w = content_w;
                    st.frame_h = content_h;
                }
            }
        });

        let full_title = if borderless {
            if title.is_empty() {
                "DuckTape — Second Monitor".to_string()
            } else {
                format!("DuckTape — {title}")
            }
        } else if title.is_empty() {
            "Remote Window — DuckTape".to_string()
        } else {
            format!("{title} — DuckTape")
        };
        let w_title: Vec<u16> = format!("{full_title}\0").encode_utf16().collect();
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(w_title.as_ptr()));
        }

        let currently_visible = unsafe { IsWindowVisible(self.hwnd).as_bool() };
        let style_changed = self.borderless != borderless;
        self.borderless = borderless;

        if style_changed {
            let style = if borderless {
                WS_POPUP.0
            } else {
                WS_OVERLAPPEDWINDOW.0
            };
            unsafe {
                SetWindowLongW(self.hwnd, GWL_STYLE, style as i32);
            }
            self.d2d_rt = None;
            self.d2d_bmp = None;
        }

        if borderless {
            if style_changed || !currently_visible {
                let w = (self.target_rect.right - self.target_rect.left).max(320);
                let h = (self.target_rect.bottom - self.target_rect.top).max(240);
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_TOPMOST),
                        self.target_rect.left,
                        self.target_rect.top,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                }
            }
        } else if style_changed
            || !currently_visible
            || (self.last_content_w == 0 && content_w > 0)
        {
            self.last_content_w = content_w;
            self.last_content_h = content_h;
            let cw = i32::from(content_w.max(320));
            let ch = i32::from(content_h.max(240));
            let mut work = self.target_rect;
            unsafe {
                let _ = SystemParametersInfoW(
                    SPI_GETWORKAREA,
                    0,
                    Some((&mut work as *mut RECT).cast()),
                    Default::default(),
                );
            }
            let work_w = (work.right - work.left).max(400);
            let work_h = (work.bottom - work.top).max(300);
            let dpi = unsafe { GetDpiForWindow(self.hwnd).max(96) };
            let mut adj = RECT {
                left: 0,
                top: 0,
                right: cw,
                bottom: ch,
            };
            unsafe {
                let _ = AdjustWindowRectExForDpi(
                    &mut adj,
                    WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0),
                    false,
                    WS_EX_APPWINDOW,
                    dpi,
                );
            }
            let ww = (adj.right - adj.left).clamp(320, work_w);
            let wh = (adj.bottom - adj.top).clamp(240, work_h);
            let wx = work.left + (work_w - ww) / 2;
            let wy = work.top + (work_h - wh) / 2;
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_NOTOPMOST),
                    wx,
                    wy,
                    ww,
                    wh,
                    SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
    }

    pub fn set_visible(&mut self, show: bool, title: Option<&str>) {
        if let Some(t) = title {
            let full = if self.borderless {
                format!("DuckTape — {t}")
            } else {
                format!("{t} — DuckTape")
            };
            let w: Vec<u16> = format!("{full}\0").encode_utf16().collect();
            unsafe {
                let _ = SetWindowTextW(self.hwnd, PCWSTR(w.as_ptr()));
            }
        }

        let currently_visible = unsafe { IsWindowVisible(self.hwnd).as_bool() };
        if show == currently_visible {
            return;
        }
        unsafe {
            if show {
                let z = if self.borderless {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                };
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(z),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                let cmd = if self.borderless {
                    SW_SHOWNOACTIVATE
                } else {
                    SW_SHOW
                };
                let _ = ShowWindow(self.hwnd, cmd);
            } else {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                self.last_content_w = 0;
                self.last_content_h = 0;
            }
        }
    }

    pub fn pump_messages(&self) {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, Some(self.hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    /// Present the latest decoded BGRA frame onto the viewer window.
    pub fn present_bgra(
        &mut self,
        w: u16,
        h: u16,
        bgra: &[u8],
        cursor_x: i16,
        cursor_y: i16,
        draw_cursor: bool,
    ) {
        if w == 0 || h == 0 || !unsafe { IsWindowVisible(self.hwnd).as_bool() } {
            return;
        }
        let expected_len = usize::from(w) * usize::from(h) * 4;
        if bgra.len() < expected_len {
            return;
        }

        self.temp_bgra.clear();
        self.temp_bgra.extend_from_slice(&bgra[..expected_len]);
        if draw_cursor && cursor_x >= 0 && cursor_y >= 0 {
            stamp_cursor_marker(&mut self.temp_bgra, w, h, cursor_x, cursor_y);
        }

        VIEWER_STATE.with(|cell| {
            if let Ok(mut b) = cell.try_borrow_mut()
                && let Some(st) = b.as_mut()
            {
                st.frame_w = w;
                st.frame_h = h;
                let canvas = st.canvas.get_or_insert_with(|| SharedCanvas {
                    width: w,
                    height: h,
                    bgra: Vec::new(),
                });
                canvas.width = w;
                canvas.height = h;
                canvas.bgra.clear();
                canvas.bgra.extend_from_slice(&self.temp_bgra);
            }
        });

        match self.tier {
            PresenterTier::Direct2dHardware => {
                if self.present_d2d(w, h).is_err() {
                    self.d2d_rt = None;
                    self.d2d_bmp = None;
                    unsafe {
                        let _ = InvalidateRect(Some(self.hwnd), None, false);
                    }
                }
            }
            PresenterTier::GdiFallback => unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            },
        }
        self.pump_messages();
    }

    fn present_d2d(&mut self, w: u16, h: u16) -> Result<(), String> {
        let factory = self.d2d_factory.as_ref().ok_or("no d2d factory")?;
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut client);
        }
        let cw = (client.right - client.left).max(1) as u32;
        let ch = (client.bottom - client.top).max(1) as u32;

        if self.d2d_rt.is_none() {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U {
                    width: cw,
                    height: ch,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            };
            let rt = unsafe { factory.CreateHwndRenderTarget(&props, &hprops) }
                .map_err(|e| format!("CreateHwndRenderTarget: {e}"))?;
            unsafe {
                rt.SetDpi(96.0, 96.0);
            }
            self.d2d_rt = Some(rt);
            self.rt_w = cw;
            self.rt_h = ch;
            self.d2d_bmp = None;
        }

        let rt = self.d2d_rt.as_ref().ok_or("missing d2d rt")?;
        if self.rt_w != cw || self.rt_h != ch {
            let sz = D2D_SIZE_U {
                width: cw,
                height: ch,
            };
            unsafe { rt.Resize(&sz) }.map_err(|e| format!("D2D Resize: {e}"))?;
            self.rt_w = cw;
            self.rt_h = ch;
        }

        if self.d2d_bmp.is_none() || self.bmp_w != w || self.bmp_h != h {
            let bprops = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let bmp = unsafe {
                rt.CreateBitmap(
                    D2D_SIZE_U {
                        width: u32::from(w),
                        height: u32::from(h),
                    },
                    Some(self.temp_bgra.as_ptr().cast()),
                    u32::from(w) * 4,
                    &bprops,
                )
            }
            .map_err(|e| format!("D2D CreateBitmap: {e}"))?;
            self.d2d_bmp = Some(bmp);
            self.bmp_w = w;
            self.bmp_h = h;
        } else if let Some(bmp) = &self.d2d_bmp {
            unsafe {
                bmp.CopyFromMemory(None, self.temp_bgra.as_ptr().cast(), u32::from(w) * 4)
            }
            .map_err(|e| format!("D2D CopyFromMemory: {e}"))?;
        }

        let bmp = self.d2d_bmp.as_ref().ok_or("missing d2d bitmap")?;
        let dst = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: cw as f32,
            bottom: ch as f32,
        };
        unsafe {
            rt.BeginDraw();
            rt.DrawBitmap(
                bmp,
                Some(&dst),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
            if let Err(e) = rt.EndDraw(None, None) {
                if e.code() == D2DERR_RECREATE_TARGET {
                    self.d2d_rt = None;
                    self.d2d_bmp = None;
                }
                return Err(format!("D2D EndDraw: {e}"));
            }
        }
        Ok(())
    }
}

impl Drop for ProjectionViewer {
    fn drop(&mut self) {
        self.d2d_bmp = None;
        self.d2d_rt = None;
        self.d2d_factory = None;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        VIEWER_STATE.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

fn stamp_cursor_marker(buf: &mut [u8], w: u16, h: u16, cursor_x: i16, cursor_y: i16) {
    let cx = (cursor_x as usize).min(usize::from(w).saturating_sub(1));
    let cy = (cursor_y as usize).min(usize::from(h).saturating_sub(1));
    let stride = usize::from(w) * 4;
    for dy in 0..10usize {
        if cy + dy >= usize::from(h) {
            break;
        }
        for dx in 0..=dy.min(8) {
            if cx + dx >= usize::from(w) {
                break;
            }
            let off = (cy + dy) * stride + (cx + dx) * 4;
            if dx == 0 || dx == dy || dy == 9 {
                buf[off] = 20;
                buf[off + 1] = 20;
                buf[off + 2] = 20;
                buf[off + 3] = 255;
            } else {
                buf[off] = 43;
                buf[off + 1] = 210;
                buf[off + 2] = 255;
                buf[off + 3] = 255;
            }
        }
    }
}

#[inline]
fn map_client_to_frame(hwnd: HWND, cx: i32, cy: i32, fw: u16, fh: u16) -> (i32, i32) {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let cw = (client.right - client.left).max(1);
    let ch = (client.bottom - client.top).max(1);
    let rw = i64::from(fw.max(1));
    let rh = i64::from(fh.max(1));
    let rx = ((i64::from(cx) * rw) / i64::from(cw)).clamp(0, rw - 1) as i32;
    let ry = ((i64::from(cy) * rh) / i64::from(ch)).clamp(0, rh - 1) as i32;
    (rx, ry)
}

#[inline]
fn client_xy_from_lparam(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as u32;
    (i32::from((raw & 0xFFFF) as i16), i32::from(((raw >> 16) & 0xFFFF) as i16))
}

#[inline]
fn extract_key_scan_flags(wparam: WPARAM, lparam: LPARAM) -> (u16, u8) {
    let vk = wparam.0 as u16;
    if vk == VK_PAUSE.0 || vk == VK_NUMLOCK.0 || vk == VK_SNAPSHOT.0 {
        return (vk, KEY_FLAG_USE_VK);
    }
    let scan = ((lparam.0 >> 16) & 0xFF) as u16;
    let mut ext = ((lparam.0 >> 24) & 1) != 0 && vk != VK_SHIFT.0;
    if vk == VK_LWIN.0 || vk == VK_RWIN.0 {
        ext = true;
    }
    let flags = if ext { KEY_FLAG_EXTENDED } else { 0 };
    (scan, flags)
}

fn emit_resize_if_needed(hwnd: HWND, st: &mut ViewerSharedState) {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let cw = (client.right - client.left).max(0) as u16;
    let ch = (client.bottom - client.top).max(0) as u16;
    if cw >= 200 && ch >= 150 && (cw != st.frame_w || ch != st.frame_h) {
        let _ = st.tx.send(ViewerEvent::Resized {
            width: cw,
            height: ch,
        });
    }
}

unsafe extern "system" fn viewer_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            let interactive = VIEWER_STATE
                .with(|cell| cell.try_borrow().ok().and_then(|b| b.as_ref().map(|s| s.interactive)))
                .unwrap_or(false);
            if interactive && (lparam.0 & 0xFFFF) == 1 {
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, IDC_ARROW) {
                        SetCursor(Some(cur));
                    }
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            VIEWER_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.buttons_down = 0;
                    let _ = st.tx.send(ViewerEvent::Closed);
                }
            });
            LRESULT(0)
        }
        WM_ENTERSIZEMOVE => {
            VIEWER_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.in_sizemove = true;
                }
            });
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_EXITSIZEMOVE => {
            VIEWER_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                {
                    st.in_sizemove = false;
                    if st.interactive {
                        emit_resize_if_needed(hwnd, st);
                    }
                }
            });
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            let kind = wparam.0;
            if kind == SIZE_MAXIMIZED_U || kind == SIZE_RESTORED_U {
                VIEWER_STATE.with(|cell| {
                    if let Ok(mut b) = cell.try_borrow_mut()
                        && let Some(st) = b.as_mut()
                        && st.interactive
                        && !st.in_sizemove
                    {
                        emit_resize_if_needed(hwnd, st);
                    }
                });
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEMOVE => {
            VIEWER_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                    && st.interactive
                    && st.last_move_sent.elapsed() >= Duration::from_millis(8)
                {
                    let (cx, cy) = client_xy_from_lparam(lparam);
                    let (rx, ry) = map_client_to_frame(hwnd, cx, cy, st.frame_w, st.frame_h);
                    st.last_move_sent = Instant::now();
                    let _ = st.tx.send(ViewerEvent::Input {
                        kind: RWIN_INPUT_MOVE,
                        x: rx,
                        y: ry,
                        param1: 0,
                        param2: 0,
                    });
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
        | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let handled = VIEWER_STATE.with(|cell| {
                let Ok(mut b) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = b.as_mut() else {
                    return false;
                };
                if !st.interactive {
                    return false;
                }
                let down = matches!(
                    msg,
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
                );
                let button: u8 = match msg {
                    WM_LBUTTONDOWN | WM_LBUTTONUP => 1,
                    WM_RBUTTONDOWN | WM_RBUTTONUP => 2,
                    WM_MBUTTONDOWN | WM_MBUTTONUP => 3,
                    _ => {
                        let hi = ((wparam.0 >> 16) & 0xFFFF) as u16;
                        if hi == 2 { 5 } else { 4 }
                    }
                };
                let bit = 1u8 << (button - 1);
                if down {
                    if st.buttons_down == 0 {
                        unsafe {
                            let _ = SetFocus(Some(hwnd));
                            let _ = SetCapture(hwnd);
                        }
                    }
                    st.buttons_down |= bit;
                } else {
                    st.buttons_down &= !bit;
                    if st.buttons_down == 0 {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    }
                }
                let (cx, cy) = client_xy_from_lparam(lparam);
                let (rx, ry) = map_client_to_frame(hwnd, cx, cy, st.frame_w, st.frame_h);
                let _ = st.tx.send(ViewerEvent::Input {
                    kind: if down {
                        RWIN_INPUT_BTN_DOWN
                    } else {
                        RWIN_INPUT_BTN_UP
                    },
                    x: rx,
                    y: ry,
                    param1: u16::from(button),
                    param2: 0,
                });
                true
            });
            if handled {
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let handled = VIEWER_STATE.with(|cell| {
                let Ok(b) = cell.try_borrow() else {
                    return false;
                };
                let Some(st) = b.as_ref() else {
                    return false;
                };
                if !st.interactive {
                    return false;
                }
                let (sx, sy) = client_xy_from_lparam(lparam);
                let mut pt = POINT { x: sx, y: sy };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                let (rx, ry) = map_client_to_frame(hwnd, pt.x, pt.y, st.frame_w, st.frame_h);
                let delta = ((wparam.0 >> 16) & 0xFFFF) as u16;
                let _ = st.tx.send(ViewerEvent::Input {
                    kind: if msg == WM_MOUSEHWHEEL {
                        RWIN_INPUT_HWHEEL
                    } else {
                        RWIN_INPUT_WHEEL
                    },
                    x: rx,
                    y: ry,
                    param1: delta,
                    param2: 0,
                });
                true
            });
            if handled {
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let vk = wparam.0 as u16;
            let alt_down = (lparam.0 & (1 << 29)) != 0;
            if vk == VK_F4.0 && alt_down {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            let handled = VIEWER_STATE.with(|cell| {
                let Ok(b) = cell.try_borrow() else {
                    return false;
                };
                let Some(st) = b.as_ref() else {
                    return false;
                };
                if !st.interactive {
                    return false;
                }
                let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                let (scan, flags) = extract_key_scan_flags(wparam, lparam);
                let _ = st.tx.send(ViewerEvent::Input {
                    kind: if down {
                        RWIN_INPUT_KEY_DOWN
                    } else {
                        RWIN_INPUT_KEY_UP
                    },
                    x: 0,
                    y: 0,
                    param1: scan,
                    param2: flags,
                });
                true
            });
            if handled {
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_KILLFOCUS => {
            VIEWER_STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(st) = b.as_mut()
                    && st.interactive
                {
                    st.buttons_down = 0;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let _ = st.tx.send(ViewerEvent::Input {
                        kind: RWIN_INPUT_FOCUS_LOST,
                        x: 0,
                        y: 0,
                        param1: 0,
                        param2: 0,
                    });
                }
            });
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_PAINT | WM_DUCK_PRESENT => {
            let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
            let hdc = unsafe { windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps) };
            let mut client = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut client);
            }
            VIEWER_STATE.with(|cell| {
                if let Ok(b) = cell.try_borrow()
                    && let Some(st) = b.as_ref()
                    && let Some(c) = st.canvas.as_ref()
                    && c.width > 0
                    && c.height > 0
                    && c.bgra.len() >= usize::from(c.width) * usize::from(c.height) * 4
                {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: i32::from(c.width),
                            biHeight: -i32::from(c.height),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    unsafe {
                        let _ = SetStretchBltMode(hdc, HALFTONE);
                        let _ = StretchDIBits(
                            hdc,
                            0,
                            0,
                            client.right - client.left,
                            client.bottom - client.top,
                            0,
                            0,
                            i32::from(c.width),
                            i32::from(c.height),
                            Some(c.bgra.as_ptr().cast::<c_void>()),
                            &bmi,
                            DIB_RGB_COLORS,
                            SRCCOPY,
                        );
                    }
                }
            });
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
