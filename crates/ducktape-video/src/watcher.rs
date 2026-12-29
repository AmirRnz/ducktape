use ducktape_protocol::{
    KEY_FLAG_EXTENDED, KEY_FLAG_USE_VK, RWIN_INPUT_BTN_DOWN, RWIN_INPUT_BTN_UP,
    RWIN_INPUT_FOCUS_LOST, RWIN_INPUT_HWHEEL, RWIN_INPUT_KEY_DOWN, RWIN_INPUT_KEY_UP,
    RWIN_INPUT_MOVE, RWIN_INPUT_WHEEL,
};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW, ToUnicodeEx, VK_CAPITAL,
    VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT,
    ChildWindowFromPointEx, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, EnumWindows,
    GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetWindowLongW, GetWindowPlacement, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IsChild,
    IsIconic, IsWindow, IsWindowVisible, IsZoomed, MSG, PM_REMOVE, PeekMessageW, PostMessageW,
    SW_RESTORE, SW_SHOWMAXIMIZED, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SetCursorPos, SetForegroundWindow, SetWindowPlacement,
    SetWindowPos, ShowWindow, SwitchToThisWindow, WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP, WS_CHILD,
    WS_EX_TOOLWINDOW, WindowFromPoint,
};
use windows::core::BOOL;

fn is_ignored_shell_class(cls: &str) -> bool {
    matches!(
        cls,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "Windows.UI.Core.CoreWindow"
            | "tooltips_class32"
            | "MultitaskingViewFrame"
            | "ForegroundStaging"
    )
}

pub fn get_window_text_raw(hwnd_raw: isize) -> String {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    get_window_text(hwnd)
}

fn get_window_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..copied as usize])
}

fn get_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let copied = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..copied as usize])
}

pub fn get_window_bounds(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast::<c_void>(),
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if hr.is_ok() || unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
        Some(rect)
    } else {
        None
    }
}

pub fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    hr.is_ok() && cloaked != 0
}

pub fn find_foreground_app_window() -> Option<(isize, String, RECT)> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return None;
        }
        let cls = get_class_name(hwnd);
        if is_ignored_shell_class(&cls) {
            return None;
        }
        let title = get_window_text(hwnd);
        let bounds = get_window_bounds(hwnd)?;
        Some((hwnd.0 as isize, title, bounds))
    }
}

/// Enumerate top-level shareable application windows in Z-order (up to 24).
pub fn list_shareable_windows() -> Vec<(isize, String)> {
    struct ListCtx {
        self_pid: u32,
        items: Vec<(isize, String)>,
    }
    let mut ctx = ListCtx {
        self_pid: unsafe { GetCurrentProcessId() },
        items: Vec::with_capacity(24),
    };

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut ListCtx) };
        if ctx.items.len() >= 24 {
            return BOOL(0);
        }
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == ctx.self_pid {
                return BOOL(1);
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if (style & WS_CHILD.0) != 0 {
                return BOOL(1);
            }
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }
            if is_window_cloaked(hwnd) {
                return BOOL(1);
            }
            let cls = get_class_name(hwnd);
            if is_ignored_shell_class(&cls) {
                return BOOL(1);
            }
            let title = get_window_text(hwnd);
            if title.is_empty() {
                return BOOL(1);
            }
            if let Some(b) = get_window_bounds(hwnd)
                && (b.right - b.left) >= 80
                && (b.bottom - b.top) >= 60
            {
                ctx.items.push((hwnd.0 as isize, title));
            }
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM((&mut ctx as *mut ListCtx) as isize));
    }
    ctx.items
}

pub fn is_window_alive_and_visible(hwnd_raw: isize) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe { IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool() }
}

pub fn is_window_minimized(hwnd_raw: isize) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe { IsWindow(Some(hwnd)).as_bool() && IsIconic(hwnd).as_bool() }
}

/// Detect UWP / WinUI hosted windows (e.g., Windows Calculator, Settings) whose CoreInput
/// pipeline ignores classic Win32 `PostMessageW` mouse/keyboard messages and requires `SendInput`.
pub fn is_uwp_app_window(hwnd_raw: isize) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return false;
    }
    let cls = get_class_name(hwnd);
    cls == "ApplicationFrameWindow" || cls == "Windows.UI.Core.CoreWindow"
}

pub fn get_foreground_app_hwnd() -> Option<isize> {
    find_foreground_app_window().map(|(h, _, _)| h)
}

pub fn save_cursor_pos() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt).ok().map(|()| (pt.x, pt.y)) }
}

pub fn restore_cursor_pos(pos: (i32, i32)) {
    unsafe {
        let _ = SetCursorPos(pos.0, pos.1);
    }
}

/// Return true if at least half of `win_rect`'s area lies inside `area`.
pub fn is_rect_mostly_in(win_rect: RECT, area: RECT) -> bool {
    let ww = i64::from((win_rect.right - win_rect.left).max(0));
    let wh = i64::from((win_rect.bottom - win_rect.top).max(0));
    let win_area = ww * wh;
    if win_area == 0 {
        return false;
    }
    let ix0 = win_rect.left.max(area.left);
    let iy0 = win_rect.top.max(area.top);
    let ix1 = win_rect.right.min(area.right);
    let iy1 = win_rect.bottom.min(area.bottom);
    let iw = i64::from((ix1 - ix0).max(0));
    let ih = i64::from((iy1 - iy0).max(0));
    (iw * ih) * 2 >= win_area
}

#[derive(Clone, Debug)]
pub struct SavedWindowPlacement {
    pub hwnd: isize,
    pub orig_normal_rect: RECT,
    pub orig_ext_rect: RECT,
    pub was_maximized: bool,
    pub was_moved: bool,
}

fn place_window_at_ext_rect(hwnd: HWND, target_ext: RECT) -> bool {
    unsafe {
        let mut raw = RECT::default();
        if GetWindowRect(hwnd, &mut raw).is_err() {
            return false;
        }
        let ext = get_window_bounds(hwnd).unwrap_or(raw);
        let pad_w = ((raw.right - raw.left) - (ext.right - ext.left)).max(0);
        let pad_h = ((raw.bottom - raw.top) - (ext.bottom - ext.top)).max(0);
        let pad_l = (ext.left - raw.left).max(0);
        let pad_t = (ext.top - raw.top).max(0);

        let vw = (target_ext.right - target_ext.left).max(240);
        let vh = (target_ext.bottom - target_ext.top).max(180);
        let nx = target_ext.left - pad_l;
        let ny = target_ext.top - pad_t;
        let nw = vw + pad_w;
        let nh = vh + pad_h;
        SetWindowPos(
            hwnd,
            None,
            nx,
            ny,
            nw,
            nh,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
        .is_ok()
    }
}

/// Move a shared window off the primary display onto a secondary parking display's work area,
/// preserving its exact original placement so it can be restored cleanly when sharing ends.
pub fn park_window_on_monitor(hwnd_raw: isize, park_work: RECT) -> Option<SavedWindowPlacement> {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        let have_wp = GetWindowPlacement(hwnd, &mut wp).is_ok();
        let was_maximized = IsZoomed(hwnd).as_bool();
        let was_minimized = IsIconic(hwnd).as_bool();
        let orig_normal_rect = if have_wp {
            wp.rcNormalPosition
        } else {
            get_window_bounds(hwnd).unwrap_or(RECT {
                left: 100,
                top: 100,
                right: 1060,
                bottom: 740,
            })
        };
        let orig_ext_rect = if was_minimized {
            orig_normal_rect
        } else {
            get_window_bounds(hwnd).unwrap_or(orig_normal_rect)
        };

        if !was_minimized && is_rect_mostly_in(orig_ext_rect, park_work) {
            return Some(SavedWindowPlacement {
                hwnd: hwnd_raw,
                orig_normal_rect,
                orig_ext_rect,
                was_maximized,
                was_moved: false,
            });
        }

        let park_w = (park_work.right - park_work.left).max(320);
        let park_h = (park_work.bottom - park_work.top).max(240);
        let cur_w = (orig_ext_rect.right - orig_ext_rect.left).clamp(240, park_w);
        let cur_h = (orig_ext_rect.bottom - orig_ext_rect.top).clamp(180, park_h);
        let target_ext = RECT {
            left: park_work.left,
            top: park_work.top,
            right: park_work.left + cur_w,
            bottom: park_work.top + cur_h,
        };

        if was_minimized || was_maximized {
            if have_wp {
                let mut park_wp = wp;
                park_wp.rcNormalPosition = target_ext;
                park_wp.showCmd = SW_SHOWNOACTIVATE.0 as u32;
                let _ = SetWindowPlacement(hwnd, &park_wp);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }

        let _ = place_window_at_ext_rect(hwnd, target_ext);
        // Handle cross-DPI WM_DPICHANGED adjustments cleanly by re-verifying once.
        if let Some(after) = get_window_bounds(hwnd)
            && !is_rect_mostly_in(after, park_work)
        {
            let _ = place_window_at_ext_rect(hwnd, target_ext);
        }

        Some(SavedWindowPlacement {
            hwnd: hwnd_raw,
            orig_normal_rect,
            orig_ext_rect,
            was_maximized,
            was_moved: true,
        })
    }
}

/// Return a window that DuckTape parked on a secondary display back to its original primary placement.
pub fn restore_parked_window(saved: &SavedWindowPlacement) {
    if !saved.was_moved {
        return;
    }
    let hwnd = HWND(saved.hwnd as *mut c_void);
    unsafe {
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if GetWindowPlacement(hwnd, &mut wp).is_ok() {
            wp.rcNormalPosition = saved.orig_normal_rect;
            wp.showCmd = if saved.was_maximized {
                SW_SHOWMAXIMIZED.0 as u32
            } else {
                SW_SHOWNOACTIVATE.0 as u32
            };
            let _ = SetWindowPlacement(hwnd, &wp);
        }
        if !saved.was_maximized {
            let _ = place_window_at_ext_rect(hwnd, saved.orig_ext_rect);
        }
    }
}

/// Virtual Display Guardian: evacuate any unshared visible top-level application window that
/// Windows moved onto a headless virtual display (e.g., after monitor sleep/wake or accidental
/// placement) right back onto the primary monitor's work area.
/// Keeps `allowed_hwnd` and any owned windows of its process untouched on the parking display.
pub fn evacuate_unshared_windows_from_monitor(
    allowed_hwnd: Option<isize>,
    vdd_rect: RECT,
    primary_work: RECT,
) -> usize {
    struct GuardCtx {
        self_pid: u32,
        allowed_hwnd: isize,
        allowed_pid: u32,
        vdd_rect: RECT,
        primary_work: RECT,
        rescued: usize,
    }

    let allowed_hwnd_raw = allowed_hwnd.unwrap_or(0);
    let mut allowed_pid = 0u32;
    if allowed_hwnd_raw != 0 {
        let ah = HWND(allowed_hwnd_raw as *mut c_void);
        unsafe {
            if IsWindow(Some(ah)).as_bool() {
                GetWindowThreadProcessId(ah, Some(&mut allowed_pid));
            }
        }
    }

    let mut ctx = GuardCtx {
        self_pid: unsafe { GetCurrentProcessId() },
        allowed_hwnd: allowed_hwnd_raw,
        allowed_pid,
        vdd_rect,
        primary_work,
        rescued: 0,
    };

    unsafe extern "system" fn guard_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut GuardCtx) };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return BOOL(1);
            }
            let hraw = hwnd.0 as isize;
            if hraw == ctx.allowed_hwnd {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == ctx.self_pid || (ctx.allowed_pid != 0 && pid == ctx.allowed_pid) {
                return BOOL(1);
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if (style & WS_CHILD.0) != 0 {
                return BOOL(1);
            }
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }
            if is_window_cloaked(hwnd) {
                return BOOL(1);
            }
            let cls = get_class_name(hwnd);
            if is_ignored_shell_class(&cls) {
                return BOOL(1);
            }
            let Some(bounds) = get_window_bounds(hwnd) else {
                return BOOL(1);
            };
            if (bounds.right - bounds.left) < 60 || (bounds.bottom - bounds.top) < 40 {
                return BOOL(1);
            }
            if !is_rect_mostly_in(bounds, ctx.vdd_rect) {
                return BOOL(1);
            }

            // Rescue stranded window back onto primary monitor!
            let pw = (ctx.primary_work.right - ctx.primary_work.left).max(320);
            let ph = (ctx.primary_work.bottom - ctx.primary_work.top).max(240);
            let was_zoomed = IsZoomed(hwnd).as_bool();
            let win_w = (bounds.right - bounds.left).clamp(240, pw);
            let win_h = (bounds.bottom - bounds.top).clamp(180, ph);
            let rel_x = (bounds.left - ctx.vdd_rect.left).clamp(0, (pw - win_w).max(0));
            let rel_y = (bounds.top - ctx.vdd_rect.top).clamp(0, (ph - win_h).max(0));
            let dest_ext = RECT {
                left: ctx.primary_work.left + rel_x,
                top: ctx.primary_work.top + rel_y,
                right: ctx.primary_work.left + rel_x + win_w,
                bottom: ctx.primary_work.top + rel_y + win_h,
            };

            let mut wp = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if was_zoomed && GetWindowPlacement(hwnd, &mut wp).is_ok() {
                wp.rcNormalPosition = RECT {
                    left: ctx.primary_work.left + 60,
                    top: ctx.primary_work.top + 40,
                    right: (ctx.primary_work.left + 60 + (pw * 4 / 5)).min(ctx.primary_work.right),
                    bottom: (ctx.primary_work.top + 40 + (ph * 4 / 5)).min(ctx.primary_work.bottom),
                };
                wp.showCmd = SW_SHOWNOACTIVATE.0 as u32;
                let _ = SetWindowPlacement(hwnd, &wp);
                let _ = place_window_at_ext_rect(hwnd, wp.rcNormalPosition);
                wp.showCmd = SW_SHOWMAXIMIZED.0 as u32;
                let _ = SetWindowPlacement(hwnd, &wp);
            } else {
                let _ = place_window_at_ext_rect(hwnd, dest_ext);
            }
            ctx.rescued += 1;
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumWindows(Some(guard_cb), LPARAM((&mut ctx as *mut GuardCtx) as isize));
    }
    ctx.rescued
}

pub fn is_window_foreground_or_owned(hwnd_raw: isize) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        if fg == hwnd {
            return true;
        }
        let mut fg_pid = 0u32;
        let mut tgt_pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        GetWindowThreadProcessId(hwnd, Some(&mut tgt_pid));
        tgt_pid != 0 && fg_pid == tgt_pid
    }
}

pub fn get_window_bounds_raw(hwnd_raw: isize) -> Option<RECT> {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
    }
    get_window_bounds(hwnd)
}

/// Bring the shared PC window to foreground/top-of-Z reliably even when another PC app is active
/// or covering `click_pt`, using `AttachThreadInput` and an occlusion Z-bump if needed.
pub fn activate_window_for_input(hwnd_raw: isize, click_pt: Option<(i32, i32)>) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }

        let mut tgt_pid = 0u32;
        let tgt_tid = GetWindowThreadProcessId(hwnd, Some(&mut tgt_pid));

        if !is_window_foreground_or_owned(hwnd_raw) {
            let cur_tid = GetCurrentThreadId();
            let fg = GetForegroundWindow();
            let fg_tid = if fg.0.is_null() {
                0
            } else {
                GetWindowThreadProcessId(fg, None)
            };
            let att_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let att_tgt = tgt_tid != 0
                && tgt_tid != cur_tid
                && tgt_tid != fg_tid
                && AttachThreadInput(cur_tid, tgt_tid, true).as_bool();

            let _ = BringWindowToTop(hwnd);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(hwnd);
            if GetForegroundWindow() != hwnd {
                SwitchToThisWindow(hwnd, true);
            }

            if att_tgt {
                let _ = AttachThreadInput(cur_tid, tgt_tid, false);
            }
            if att_fg {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
        }

        if let Some((sx, sy)) = click_pt
            && tgt_pid != 0
        {
            let hit = WindowFromPoint(POINT { x: sx, y: sy });
            if !hit.0.is_null() {
                let root = GetAncestor(hit, GA_ROOT);
                let check = if root.0.is_null() { hit } else { root };
                let mut hit_pid = 0u32;
                GetWindowThreadProcessId(check, Some(&mut hit_pid));
                if hit_pid != tgt_pid {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE,
                    );
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_NOTOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE,
                    );
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }
        true
    }
}

pub fn resize_window_to_size(
    hwnd_raw: isize,
    width: i32,
    height: i32,
    work_area: RECT,
) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let work_w = (work_area.right - work_area.left).max(320);
        let work_h = (work_area.bottom - work_area.top).max(240);
        let vw = width.clamp(240, work_w);
        let vh = height.clamp(180, work_h);
        if IsZoomed(hwnd).as_bool() && (vw < work_w || vh < work_h) {
            let mut wp = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if GetWindowPlacement(hwnd, &mut wp).is_ok() {
                wp.showCmd = SW_SHOWNOACTIVATE.0 as u32;
                let _ = SetWindowPlacement(hwnd, &wp);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }

        let mut raw = RECT::default();
        if GetWindowRect(hwnd, &mut raw).is_err() {
            return false;
        }
        let ext = get_window_bounds(hwnd).unwrap_or(raw);
        let pad_w = ((raw.right - raw.left) - (ext.right - ext.left)).max(0);
        let pad_h = ((raw.bottom - raw.top) - (ext.bottom - ext.top)).max(0);
        let pad_l = (ext.left - raw.left).max(0);
        let pad_t = (ext.top - raw.top).max(0);

        let raw_w = vw + pad_w;
        let raw_h = vh + pad_h;
        let min_x = work_area.left - pad_l;
        let max_x = (work_area.right - vw - pad_l).max(min_x);
        let min_y = work_area.top - pad_t;
        let max_y = (work_area.bottom - vh - pad_t).max(min_y);
        let nx = raw.left.clamp(min_x, max_x);
        let ny = raw.top.clamp(min_y, max_y);
        SetWindowPos(hwnd, None, nx, ny, raw_w, raw_h, SWP_NOZORDER | SWP_NOACTIVATE).is_ok()
    }
}

pub struct WindowDragWatcher {
    hooks: Vec<HWINEVENTHOOK>,
    dragging: Arc<AtomicBool>,
}

unsafe impl Send for WindowDragWatcher {}

impl WindowDragWatcher {
    pub fn new() -> Self {
        let dragging = Arc::new(AtomicBool::new(false));
        DRAG_FLAG.with(|cell| {
            *cell.borrow_mut() = Some(Arc::clone(&dragging));
        });
        let mut hooks = Vec::new();
        unsafe {
            let h = SetWinEventHook(
                EVENT_SYSTEM_MOVESIZESTART,
                EVENT_SYSTEM_MOVESIZEEND,
                None,
                Some(drag_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            if !h.is_invalid() {
                hooks.push(h);
            }
        }
        Self { hooks, dragging }
    }

    pub fn poll_is_dragging(&mut self) -> bool {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {}
        }
        self.dragging.load(Ordering::Acquire)
    }
}

impl Default for WindowDragWatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WindowDragWatcher {
    fn drop(&mut self) {
        for h in self.hooks.drain(..) {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        DRAG_FLAG.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

thread_local! {
    static DRAG_FLAG: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

unsafe extern "system" fn drag_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _id_thread: u32,
    _event_time: u32,
) {
    if id_object != 0 {
        return;
    }
    DRAG_FLAG.with(|cell| {
        if let Ok(b) = cell.try_borrow()
            && let Some(flag) = b.as_ref()
        {
            if event == EVENT_SYSTEM_MOVESIZESTART {
                flag.store(true, Ordering::Release);
            } else if event == EVENT_SYSTEM_MOVESIZEEND {
                flag.store(false, Ordering::Release);
            }
        }
    });
}

const MK_LBUTTON: usize = 0x0001;
const MK_RBUTTON: usize = 0x0002;
const MK_SHIFT: usize = 0x0004;
const MK_CONTROL: usize = 0x0008;
const MK_MBUTTON: usize = 0x0010;
const MK_XBUTTON1: usize = 0x0020;
const MK_XBUTTON2: usize = 0x0040;

#[inline]
fn pack_point_lparam(x: i32, y: i32) -> LPARAM {
    let lo = (x as i16 as u16) as usize;
    let hi = (y as i16 as u16) as usize;
    LPARAM(((hi << 16) | lo) as isize)
}

/// Dispatches mouse, scroll, and keyboard input directly to a shared PC window's Win32 message
/// queue without changing Z-order, stealing main-PC focus, or moving the main-PC cursor.
pub struct BackgroundWindowInput {
    last_root_hwnd: isize,
    last_target_hwnd: isize,
    held_buttons: u8,
    shift_down: bool,
    ctrl_down: bool,
    alt_down: bool,
}

impl Default for BackgroundWindowInput {
    fn default() -> Self {
        Self::new()
    }
}

impl BackgroundWindowInput {
    pub fn new() -> Self {
        Self {
            last_root_hwnd: 0,
            last_target_hwnd: 0,
            held_buttons: 0,
            shift_down: false,
            ctrl_down: false,
            alt_down: false,
        }
    }

    pub fn reset(&mut self) {
        self.release_held_buttons();
        self.last_root_hwnd = 0;
        self.last_target_hwnd = 0;
        self.shift_down = false;
        self.ctrl_down = false;
        self.alt_down = false;
    }

    fn mk_flags(&self) -> usize {
        let mut f = 0usize;
        if (self.held_buttons & (1 << 0)) != 0 {
            f |= MK_LBUTTON;
        }
        if (self.held_buttons & (1 << 1)) != 0 {
            f |= MK_RBUTTON;
        }
        if (self.held_buttons & (1 << 2)) != 0 {
            f |= MK_MBUTTON;
        }
        if (self.held_buttons & (1 << 3)) != 0 {
            f |= MK_XBUTTON1;
        }
        if (self.held_buttons & (1 << 4)) != 0 {
            f |= MK_XBUTTON2;
        }
        if self.shift_down {
            f |= MK_SHIFT;
        }
        if self.ctrl_down {
            f |= MK_CONTROL;
        }
        f
    }

    fn resolve_child_target(root: HWND, sx: i32, sy: i32) -> (HWND, i32, i32) {
        unsafe {
            let mut cur = root;
            for _ in 0..12 {
                let mut pt = POINT { x: sx, y: sy };
                if !ScreenToClient(cur, &mut pt).as_bool() {
                    return (cur, 0, 0);
                }
                let child = ChildWindowFromPointEx(
                    cur,
                    pt,
                    CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
                );
                if child.0.is_null() || child == cur {
                    return (cur, pt.x, pt.y);
                }
                cur = child;
            }
            let mut pt = POINT { x: sx, y: sy };
            let _ = ScreenToClient(cur, &mut pt);
            (cur, pt.x, pt.y)
        }
    }

    fn valid_last_target(&self, root: HWND) -> Option<HWND> {
        if self.last_target_hwnd == 0 || self.last_root_hwnd != (root.0 as isize) {
            return None;
        }
        let t = HWND(self.last_target_hwnd as *mut c_void);
        unsafe {
            if IsWindow(Some(t)).as_bool() && (t == root || IsChild(root, t).as_bool()) {
                Some(t)
            } else {
                None
            }
        }
    }

    fn release_held_buttons(&mut self) {
        if self.held_buttons == 0 {
            return;
        }
        let target = if self.last_target_hwnd != 0 {
            HWND(self.last_target_hwnd as *mut c_void)
        } else {
            HWND(self.last_root_hwnd as *mut c_void)
        };
        let buttons = self.held_buttons;
        self.held_buttons = 0;
        if target.0.is_null() || !unsafe { IsWindow(Some(target)).as_bool() } {
            return;
        }
        let lp = pack_point_lparam(0, 0);
        for b in 1..=5u8 {
            if (buttons & (1 << (b - 1))) != 0 {
                let (msg, wp) = match b {
                    1 => (WM_LBUTTONUP, 0usize),
                    2 => (WM_RBUTTONUP, 0usize),
                    3 => (WM_MBUTTONUP, 0usize),
                    4 => (WM_XBUTTONUP, 1usize << 16),
                    5 => (WM_XBUTTONUP, 2usize << 16),
                    _ => continue,
                };
                unsafe {
                    let _ = PostMessageW(Some(target), msg, WPARAM(wp), lp);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn dispatch(
        &mut self,
        hwnd_raw: isize,
        ox: i32,
        oy: i32,
        kind: u8,
        x: i32,
        y: i32,
        param1: u16,
        param2: u8,
    ) {
        let root = HWND(hwnd_raw as *mut c_void);
        if root.0.is_null() || !unsafe { IsWindow(Some(root)).as_bool() } {
            return;
        }
        if self.last_root_hwnd != hwnd_raw {
            self.release_held_buttons();
            self.last_root_hwnd = hwnd_raw;
            self.last_target_hwnd = 0;
        }

        let sx = ox + x;
        let sy = oy + y;

        match kind {
            RWIN_INPUT_MOVE => {
                let (target, cx, cy) = if self.held_buttons != 0
                    && let Some(t) = self.valid_last_target(root)
                {
                    let mut pt = POINT { x: sx, y: sy };
                    unsafe {
                        let _ = ScreenToClient(t, &mut pt);
                    }
                    (t, pt.x, pt.y)
                } else {
                    Self::resolve_child_target(root, sx, sy)
                };
                unsafe {
                    let _ = PostMessageW(
                        Some(target),
                        WM_MOUSEMOVE,
                        WPARAM(self.mk_flags()),
                        pack_point_lparam(cx, cy),
                    );
                }
            }
            RWIN_INPUT_BTN_DOWN => {
                let btn = param1 as u8;
                let (target, cx, cy) = Self::resolve_child_target(root, sx, sy);
                if (1..=5).contains(&btn) {
                    self.held_buttons |= 1 << (btn - 1);
                }
                self.last_target_hwnd = target.0 as isize;
                let lp = pack_point_lparam(cx, cy);
                let mk = self.mk_flags();
                let (msg, wp) = match btn {
                    1 => (WM_LBUTTONDOWN, mk),
                    2 => (WM_RBUTTONDOWN, mk),
                    3 => (WM_MBUTTONDOWN, mk),
                    4 => (WM_XBUTTONDOWN, mk | (1usize << 16)),
                    5 => (WM_XBUTTONDOWN, mk | (2usize << 16)),
                    _ => return,
                };
                unsafe {
                    let _ = PostMessageW(Some(target), WM_MOUSEMOVE, WPARAM(mk), lp);
                    let _ = PostMessageW(Some(target), msg, WPARAM(wp), lp);
                }
            }
            RWIN_INPUT_BTN_UP => {
                let btn = param1 as u8;
                if (1..=5).contains(&btn) {
                    self.held_buttons &= !(1 << (btn - 1));
                }
                let (target, cx, cy) = if let Some(t) = self.valid_last_target(root) {
                    let mut pt = POINT { x: sx, y: sy };
                    unsafe {
                        let _ = ScreenToClient(t, &mut pt);
                    }
                    (t, pt.x, pt.y)
                } else {
                    Self::resolve_child_target(root, sx, sy)
                };
                let lp = pack_point_lparam(cx, cy);
                let mk = self.mk_flags();
                let (msg, wp) = match btn {
                    1 => (WM_LBUTTONUP, mk),
                    2 => (WM_RBUTTONUP, mk),
                    3 => (WM_MBUTTONUP, mk),
                    4 => (WM_XBUTTONUP, mk | (1usize << 16)),
                    5 => (WM_XBUTTONUP, mk | (2usize << 16)),
                    _ => return,
                };
                unsafe {
                    let _ = PostMessageW(Some(target), msg, WPARAM(wp), lp);
                }
            }
            RWIN_INPUT_WHEEL | RWIN_INPUT_HWHEEL => {
                let (target, _, _) = Self::resolve_child_target(root, sx, sy);
                let delta_bits = (param1 as usize) << 16;
                let wp = WPARAM(delta_bits | self.mk_flags());
                let lp = pack_point_lparam(sx, sy);
                let msg = if kind == RWIN_INPUT_HWHEEL {
                    WM_MOUSEHWHEEL
                } else {
                    WM_MOUSEWHEEL
                };
                unsafe {
                    let _ = PostMessageW(Some(target), msg, wp, lp);
                }
            }
            RWIN_INPUT_KEY_DOWN | RWIN_INPUT_KEY_UP => {
                let down = kind == RWIN_INPUT_KEY_DOWN;
                let target = self.valid_last_target(root).unwrap_or(root);
                let use_vk = (param2 & KEY_FLAG_USE_VK) != 0;
                let ext = (param2 & KEY_FLAG_EXTENDED) != 0;
                unsafe {
                    let tid = GetWindowThreadProcessId(target, None);
                    let hkl = GetKeyboardLayout(tid);
                    let (vk, scan_byte) = if use_vk {
                        (u32::from(param1), 0u32)
                    } else {
                        let sc = u32::from(param1 & 0xFF);
                        let sc_ext = if ext { 0xE000 | sc } else { sc };
                        let mapped = MapVirtualKeyExW(sc_ext, MAPVK_VSC_TO_VK_EX, Some(hkl));
                        let vk = if mapped != 0 {
                            mapped
                        } else {
                            MapVirtualKeyExW(sc, MAPVK_VSC_TO_VK_EX, Some(hkl))
                        };
                        (vk, sc)
                    };
                    if vk == 0 {
                        return;
                    }
                    match vk as u16 {
                        v if v == VK_SHIFT.0 || v == VK_LSHIFT.0 || v == VK_RSHIFT.0 => {
                            self.shift_down = down;
                        }
                        v if v == VK_CONTROL.0 || v == VK_LCONTROL.0 || v == VK_RCONTROL.0 => {
                            self.ctrl_down = down;
                        }
                        v if v == VK_MENU.0 || v == VK_LMENU.0 || v == VK_RMENU.0 => {
                            self.alt_down = down;
                        }
                        _ => {}
                    }

                    let ext_bit = if ext { 1usize << 24 } else { 0 };
                    let lp_val = if down {
                        1usize | ((scan_byte as usize) << 16) | ext_bit
                    } else {
                        1usize
                            | ((scan_byte as usize) << 16)
                            | ext_bit
                            | (1usize << 30)
                            | (1usize << 31)
                    };
                    let msg = if self.alt_down {
                        if down { WM_SYSKEYDOWN } else { WM_SYSKEYUP }
                    } else if down {
                        WM_KEYDOWN
                    } else {
                        WM_KEYUP
                    };

                    if down && !self.ctrl_down && !self.alt_down {
                        let mut ks = [0u8; 256];
                        if self.shift_down {
                            ks[usize::from(VK_SHIFT.0)] = 0x80;
                            ks[usize::from(VK_LSHIFT.0)] = 0x80;
                        }
                        if (GetKeyState(i32::from(VK_CAPITAL.0)) & 1) != 0 {
                            ks[usize::from(VK_CAPITAL.0)] = 0x01;
                        }
                        let mut utf16 = [0u16; 8];
                        let n = ToUnicodeEx(vk, scan_byte, &ks, &mut utf16, 0, Some(hkl));
                        if n > 0 {
                            let mut posted_printable = false;
                            for &ch in &utf16[..(n as usize).min(utf16.len())] {
                                if ch >= 0x20 {
                                    let _ = PostMessageW(
                                        Some(target),
                                        WM_CHAR,
                                        WPARAM(usize::from(ch)),
                                        LPARAM(lp_val as isize),
                                    );
                                    posted_printable = true;
                                }
                            }
                            // Printable chars are delivered solely via WM_CHAR so the target app's
                            // TranslateMessage does not emit a second duplicate character while
                            // preserving Shift/layout casing from ToUnicodeEx.
                            if posted_printable {
                                return;
                            }
                        }
                    }

                    let _ = PostMessageW(Some(target), msg, WPARAM(vk as usize), LPARAM(lp_val as isize));
                }
            }
            RWIN_INPUT_FOCUS_LOST => {
                self.release_held_buttons();
                self.shift_down = false;
                self.ctrl_down = false;
                self.alt_down = false;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_rect_mostly_in;
    use windows::Win32::Foundation::RECT;

    #[test]
    fn rect_mostly_in_checks_half_area_overlap() {
        let mon2 = RECT {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        let on_mon1 = RECT {
            left: 100,
            top: 100,
            right: 1100,
            bottom: 700,
        };
        let on_mon2 = RECT {
            left: 1920,
            top: 0,
            right: 2920,
            bottom: 600,
        };
        let mostly_mon2 = RECT {
            left: 1720,
            top: 0,
            right: 2720,
            bottom: 600,
        };
        let mostly_mon1 = RECT {
            left: 1220,
            top: 0,
            right: 2220,
            bottom: 600,
        };
        assert!(!is_rect_mostly_in(on_mon1, mon2));
        assert!(is_rect_mostly_in(on_mon2, mon2));
        assert!(is_rect_mostly_in(mostly_mon2, mon2));
        assert!(!is_rect_mostly_in(mostly_mon1, mon2));
    }
}
