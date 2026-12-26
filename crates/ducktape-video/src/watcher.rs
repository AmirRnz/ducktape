use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, EnumWindows, GA_ROOT,
    GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowLongW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HWND_NOTOPMOST,
    HWND_TOP, HWND_TOPMOST, IsIconic, IsWindow, IsWindowVisible, IsZoomed, MSG, PM_REMOVE,
    PeekMessageW, SW_RESTORE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos, ShowWindow, SwitchToThisWindow,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_CHILD, WS_EX_TOOLWINDOW, WindowFromPoint,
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
            | "ApplicationFrameWindow"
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
            let _ = ShowWindow(hwnd, SW_RESTORE);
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
