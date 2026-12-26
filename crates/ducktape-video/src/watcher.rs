use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::core::BOOL;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CLOAKED, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW,
    EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, EnumWindows,
    GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowPlacement, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, GWL_EXSTYLE, GWL_STYLE,
    IsIconic, IsWindow, IsWindowVisible, MSG, PeekMessageW, PM_REMOVE, SetForegroundWindow,
    SetWindowPlacement, SetWindowPos, ShowWindow, SW_RESTORE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOZORDER, WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_CHILD,
    WS_EX_TOOLWINDOW,
};

#[derive(Clone, Debug)]
pub struct VirtualWindowPresence {
    pub any_window_on_virtual: bool,
    pub top_title: String,
    pub is_dragging: bool,
}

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

fn rects_intersect_significant(a: RECT, b: RECT) -> bool {
    let ix1 = a.left.max(b.left);
    let iy1 = a.top.max(b.top);
    let ix2 = a.right.min(b.right);
    let iy2 = a.bottom.min(b.bottom);
    (ix2 - ix1) >= 24 && (iy2 - iy1) >= 24
}

pub fn find_windows_in_rect(target: RECT) -> Option<String> {
    struct SearchCtx {
        target: RECT,
        found: Option<String>,
    }
    let mut ctx = SearchCtx {
        target,
        found: None,
    };

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut SearchCtx) };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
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
            if let Some(bounds) = get_window_bounds(hwnd) {
                if (bounds.right - bounds.left) < 40 || (bounds.bottom - bounds.top) < 40 {
                    return BOOL(1);
                }
                if rects_intersect_significant(bounds, ctx.target) {
                    let title = get_window_text(hwnd);
                    if !title.is_empty() {
                        ctx.found = Some(title);
                        return BOOL(0);
                    }
                }
            }
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM((&mut ctx as *mut SearchCtx) as isize));
    }
    ctx.found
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
        let mut raw_rect = RECT::default();
        if GetWindowRect(hwnd, &mut raw_rect).is_err() {
            raw_rect = get_window_bounds(hwnd)?;
        }
        Some((hwnd.0 as isize, title, raw_rect))
    }
}

pub fn is_valid_app_window(hwnd_raw: isize) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe { IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
}

pub fn get_window_bounds_raw(hwnd_raw: isize) -> Option<RECT> {
    get_window_bounds(HWND(hwnd_raw as *mut c_void))
}

pub fn bring_window_to_foreground(hwnd_raw: isize) {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() && GetForegroundWindow() != hwnd {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

pub fn restore_window_to_rect(hwnd_raw: isize, rect: RECT) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let w = (rect.right - rect.left).max(200);
        let h = (rect.bottom - rect.top).max(150);
        SetWindowPos(hwnd, None, rect.left, rect.top, w, h, SWP_NOZORDER).is_ok()
    }
}

/// Update `rcNormalPosition` (and position if visible/unminimized) without un-minimizing a window.
pub fn restore_hidden_or_minimized_placement(hwnd_raw: isize, rect: RECT) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if GetWindowPlacement(hwnd, &mut wp).is_ok() {
            wp.rcNormalPosition = rect;
            let _ = SetWindowPlacement(hwnd, &wp);
        }
        if !IsIconic(hwnd).as_bool() {
            let w = (rect.right - rect.left).max(200);
            let h = (rect.bottom - rect.top).max(150);
            let _ = SetWindowPos(
                hwnd,
                None,
                rect.left,
                rect.top,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        true
    }
}

pub fn resize_window_to_size(
    hwnd_raw: isize,
    width: i32,
    height: i32,
    clamp_rect: Option<RECT>,
) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let (max_w, max_h) = match clamp_rect {
            Some(vr) => ((vr.right - vr.left).max(320), (vr.bottom - vr.top).max(240)),
            None => (3840, 2160),
        };
        let w = width.clamp(240, max_w);
        let h = height.clamp(180, max_h);
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            w,
            h,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .is_ok()
    }
}

pub fn stage_window_on_virtual(hwnd_raw: isize, vdd_rect: RECT) -> Option<RECT> {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let mut cur = RECT::default();
        if GetWindowRect(hwnd, &mut cur).is_err() {
            cur = get_window_bounds(hwnd)?;
        }
        let vw = (vdd_rect.right - vdd_rect.left).max(320);
        let vh = (vdd_rect.bottom - vdd_rect.top).max(240);
        let w = (cur.right - cur.left).clamp(320, (vw - 24).max(320));
        let h = (cur.bottom - cur.top).clamp(240, (vh - 24).max(240));
        let x = vdd_rect.left + 12;
        let y = vdd_rect.top + 12;
        if SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE).is_ok() {
            get_window_bounds(hwnd).or(Some(RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            }))
        } else {
            None
        }
    }
}

pub fn teleport_window_to_rect(hwnd_raw: isize, target: RECT) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let cur = get_window_bounds(hwnd).unwrap_or(RECT {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 700,
        });
        let tw = (target.right - target.left).max(200);
        let th = (target.bottom - target.top).max(200);
        let w = (cur.right - cur.left).clamp(320, tw);
        let h = (cur.bottom - cur.top).clamp(240, th);
        let x = target.left + (tw - w) / 2;
        let y = target.top + (th - h) / 2;
        SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE).is_ok()
    }
}

struct HookFlags {
    dirty: AtomicBool,
    dragging: AtomicBool,
}

pub struct SmartSleepWatcher {
    virtual_rect: Option<RECT>,
    last_awake: bool,
    last_title: String,
    empty_since: Option<Instant>,
    hooks: Vec<HWINEVENTHOOK>,
    flags: Arc<HookFlags>,
}

unsafe impl Send for SmartSleepWatcher {}

impl SmartSleepWatcher {
    pub fn new(virtual_rect: Option<RECT>) -> Self {
        let flags = Arc::new(HookFlags {
            dirty: AtomicBool::new(true),
            dragging: AtomicBool::new(false),
        });
        // SetWinEventHook must run on a thread pumping messages; caller polls pump_and_check().
        let mut hooks = Vec::new();
        let flag_ptr = Arc::as_ptr(&flags) as usize;
        let _ = flag_ptr;
        // Register lightweight out-of-context hooks stored in TLS
        HOOK_FLAGS.with(|cell| {
            *cell.borrow_mut() = Some(Arc::clone(&flags));
        });
        unsafe {
            if let h = SetWinEventHook(
                EVENT_SYSTEM_MOVESIZESTART,
                EVENT_SYSTEM_MOVESIZEEND,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            ) && !h.is_invalid()
            {
                hooks.push(h);
            }
            if let h = SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_HIDE,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            ) && !h.is_invalid()
            {
                hooks.push(h);
            }
            if let h = SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_UNCLOAKED,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            ) && !h.is_invalid()
            {
                hooks.push(h);
            }
            if let h = SetWinEventHook(
                EVENT_OBJECT_CLOAKED,
                EVENT_OBJECT_UNCLOAKED,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            ) && !h.is_invalid()
            {
                hooks.push(h);
            }
        }

        Self {
            virtual_rect,
            last_awake: false,
            last_title: String::new(),
            empty_since: None,
            hooks,
            flags,
        }
    }

    pub fn set_virtual_rect(&mut self, rect: RECT) {
        self.virtual_rect = Some(rect);
        self.flags.dirty.store(true, Ordering::Release);
    }

    /// Pump any queued WinEventHook messages and evaluate current sleep/wake state
    /// with a 400ms empty debounce so quick window transitions don't flicker.
    pub fn poll(&mut self) -> VirtualWindowPresence {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {}
        }

        if let Some(vr) = self.virtual_rect {
            if self.flags.dirty.swap(false, Ordering::AcqRel) {
                if let Some(title) = find_windows_in_rect(vr) {
                    self.last_awake = true;
                    self.last_title = title;
                    self.empty_since = None;
                } else if self.last_awake {
                    let since = self.empty_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= Duration::from_millis(400) {
                        self.last_awake = false;
                        self.last_title.clear();
                        self.empty_since = None;
                    } else {
                        // Re-check after debounce expires
                        self.flags.dirty.store(true, Ordering::Release);
                    }
                }
            }
        } else {
            self.last_awake = false;
            self.last_title.clear();
        }

        VirtualWindowPresence {
            any_window_on_virtual: self.last_awake,
            top_title: self.last_title.clone(),
            is_dragging: self.flags.dragging.load(Ordering::Acquire),
        }
    }
}

impl Drop for SmartSleepWatcher {
    fn drop(&mut self) {
        for h in self.hooks.drain(..) {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        HOOK_FLAGS.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

thread_local! {
    static HOOK_FLAGS: std::cell::RefCell<Option<Arc<HookFlags>>> = const { std::cell::RefCell::new(None) };
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _id_thread: u32,
    _event_time: u32,
) {
    if id_object != 0 {
        return; // Only top-level window objects (OBJID_WINDOW == 0)
    }
    HOOK_FLAGS.with(|cell| {
        if let Ok(b) = cell.try_borrow()
            && let Some(flags) = b.as_ref()
        {
            if event == EVENT_SYSTEM_MOVESIZESTART {
                flags.dragging.store(true, Ordering::Release);
            } else if event == EVENT_SYSTEM_MOVESIZEEND {
                flags.dragging.store(false, Ordering::Release);
            }
            flags.dirty.store(true, Ordering::Release);
        }
    });
}
