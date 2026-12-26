use crate::inject::DUCKTAPE_EXTRA_INFO;
use ducktape_net::input_transport::CapturedInputEvent;
use ducktape_protocol::{KEY_FLAG_EXTENDED, KEY_FLAG_USE_VK, MonitorEdge};
use rtrb::Producer;
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, GetCurrentThread,
    SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
    MOUSEEVENTF_LEFTUP, MOUSEINPUT, RegisterHotKey, SendInput, UnregisterHotKey, VIRTUAL_KEY,
    VK_LBUTTON, VK_LWIN, VK_NUMLOCK, VK_PAUSE, VK_RWIN, VK_SNAPSHOT,
};
use windows::Win32::UI::Input::{
    GetRawInputBuffer, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK,
    RIDEV_REMOVE, RegisterRawInputDevices, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetCursorPos, GetMessageW, GetSystemMetrics, HHOOK, HWND_MESSAGE, KBDLLHOOKSTRUCT,
    LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PostMessageW,
    PostQuitMessage, RegisterClassW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SetCursorPos, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_DESTROY, WM_HOTKEY, WM_INPUT, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN,
    WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW,
};
use windows::core::PCWSTR;

const WM_DUCK_QUIT: u32 = WM_APP + 10;
const WM_DUCK_RELEASE: u32 = WM_APP + 11;
const WM_DUCK_SET_ACTIVE: u32 = WM_APP + 12;

const HOTKEY_PANIC_RELEASE: i32 = 1;
const HOTKEY_TELEPORT_WIN: i32 = 2;
const HOTKEY_TOGGLE_DISPLAY: i32 = 3;

#[derive(Clone, Debug)]
pub struct CaptureLayout {
    pub server_rect: RECT,
    pub client_w: i32,
    pub client_h: i32,
    pub edge: MonitorEdge,
    pub vertical_offset_px: i32,
    pub edge_resistance_px: i32,
    pub corner_deadzone_px: i32,
    pub virtual_monitor_rect: Option<RECT>,
    pub seamless_window_mode: bool,
}

impl Default for CaptureLayout {
    fn default() -> Self {
        Self {
            server_rect: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            client_w: 1366,
            client_h: 768,
            edge: MonitorEdge::Right,
            vertical_offset_px: 0,
            edge_resistance_px: 8,
            corner_deadzone_px: 48,
            virtual_monitor_rect: None,
            seamless_window_mode: true,
        }
    }
}

pub struct SharedCaptureState {
    pub capturing: AtomicBool,
    pub edge_guard_empty_vdd: AtomicBool,
    pub dragging_window: AtomicBool,
    pub seamless_window_mode: AtomicBool,
    pub remote_w: AtomicI32,
    pub remote_h: AtomicI32,
    pub remote_x: AtomicI32,
    pub remote_y: AtomicI32,
    pub edge_u8: AtomicU8,
    pub edge_resistance: AtomicI32,
    pub corner_deadzone: AtomicI32,
    pub pc_left: AtomicI32,
    pub pc_top: AtomicI32,
    pub pc_right: AtomicI32,
    pub pc_bottom: AtomicI32,
    pub vdd_present: AtomicBool,
    pub vdd_left: AtomicI32,
    pub vdd_top: AtomicI32,
    pub vdd_right: AtomicI32,
    pub vdd_bottom: AtomicI32,
}

impl SharedCaptureState {
    pub fn from_layout(layout: &CaptureLayout) -> Self {
        let (vdd_present, vl, vt, vr, vb) = match layout.virtual_monitor_rect {
            Some(r) => (true, r.left, r.top, r.right, r.bottom),
            None => (false, 0, 0, 0, 0),
        };
        Self {
            capturing: AtomicBool::new(false),
            edge_guard_empty_vdd: AtomicBool::new(true),
            dragging_window: AtomicBool::new(false),
            seamless_window_mode: AtomicBool::new(layout.seamless_window_mode),
            remote_w: AtomicI32::new(layout.client_w.max(1)),
            remote_h: AtomicI32::new(layout.client_h.max(1)),
            remote_x: AtomicI32::new(layout.client_w / 2),
            remote_y: AtomicI32::new(layout.client_h / 2),
            edge_u8: AtomicU8::new(layout.edge as u8),
            edge_resistance: AtomicI32::new(layout.edge_resistance_px.max(0)),
            corner_deadzone: AtomicI32::new(layout.corner_deadzone_px.max(0)),
            pc_left: AtomicI32::new(layout.server_rect.left),
            pc_top: AtomicI32::new(layout.server_rect.top),
            pc_right: AtomicI32::new(layout.server_rect.right),
            pc_bottom: AtomicI32::new(layout.server_rect.bottom),
            vdd_present: AtomicBool::new(vdd_present),
            vdd_left: AtomicI32::new(vl),
            vdd_top: AtomicI32::new(vt),
            vdd_right: AtomicI32::new(vr),
            vdd_bottom: AtomicI32::new(vb),
        }
    }

    pub fn update_layout(&self, layout: &CaptureLayout) {
        self.remote_w.store(layout.client_w.max(1), Ordering::Release);
        self.remote_h.store(layout.client_h.max(1), Ordering::Release);
        self.edge_u8.store(layout.edge as u8, Ordering::Release);
        self.edge_resistance
            .store(layout.edge_resistance_px.max(0), Ordering::Release);
        self.corner_deadzone
            .store(layout.corner_deadzone_px.max(0), Ordering::Release);
        self.seamless_window_mode
            .store(layout.seamless_window_mode, Ordering::Release);
        self.pc_left.store(layout.server_rect.left, Ordering::Release);
        self.pc_top.store(layout.server_rect.top, Ordering::Release);
        self.pc_right.store(layout.server_rect.right, Ordering::Release);
        self.pc_bottom.store(layout.server_rect.bottom, Ordering::Release);
        match layout.virtual_monitor_rect {
            Some(r) => {
                self.vdd_left.store(r.left, Ordering::Release);
                self.vdd_top.store(r.top, Ordering::Release);
                self.vdd_right.store(r.right, Ordering::Release);
                self.vdd_bottom.store(r.bottom, Ordering::Release);
                self.vdd_present.store(true, Ordering::Release);
            }
            None => self.vdd_present.store(false, Ordering::Release),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum CaptureActionSignal {
    TeleportActiveWindow,
    ToggleNativeVsVdd,
}

struct ThreadHookState {
    producer: Producer<CapturedInputEvent>,
    shared: Arc<SharedCaptureState>,
    hwnd: HWND,
    overshoot: i32,
    park_x: i32,
    park_y: i32,
    last_warp_ignore_x: i32,
    last_warp_ignore_y: i32,
    ignore_next_warp: bool,
    held_local_keys: Vec<(u16, u8)>,
    raw_buf: Vec<u8>,
    on_signal: Option<Box<dyn FnMut(CaptureActionSignal)>>,
}

thread_local! {
    static HOOK_TLS: RefCell<Option<ThreadHookState>> = const { RefCell::new(None) };
}

pub struct CaptureHandle {
    hwnd: HWND,
    pub shared: Arc<SharedCaptureState>,
}

unsafe impl Send for CaptureHandle {}
unsafe impl Sync for CaptureHandle {}

impl CaptureHandle {
    pub fn force_release_local(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_DUCK_RELEASE, WPARAM(0), LPARAM(0));
        }
    }

    pub fn set_remote_active(&self, active: bool) {
        unsafe {
            let _ = PostMessageW(
                Some(self.hwnd),
                WM_DUCK_SET_ACTIVE,
                WPARAM(usize::from(active)),
                LPARAM(0),
            );
        }
    }

    pub fn stop(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_DUCK_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

fn register_raw_mouse(hwnd: HWND, enable: bool) {
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: if enable { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if enable { hwnd } else { HWND::default() },
    };
    unsafe {
        let _ = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
    }
}

#[inline]
fn push_tls(ev: CapturedInputEvent) {
    HOOK_TLS.with(|cell| {
        if let Ok(mut borrow) = cell.try_borrow_mut()
            && let Some(st) = borrow.as_mut()
        {
            let _ = st.producer.push(ev);
        }
    });
}

fn release_local_held_keys(st: &mut ThreadHookState) {
    if st.held_local_keys.is_empty() {
        return;
    }
    let mut batch = Vec::with_capacity(st.held_local_keys.len());
    for &(scan, flags) in &st.held_local_keys {
        let use_vk = (flags & KEY_FLAG_USE_VK) != 0;
        let ext = (flags & KEY_FLAG_EXTENDED) != 0;
        let mut dw_flags = KEYEVENTF_KEYUP;
        if !use_vk {
            dw_flags |= KEYEVENTF_SCANCODE;
        }
        if ext {
            dw_flags |= KEYEVENTF_EXTENDEDKEY;
        }
        batch.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: if use_vk {
                        VIRTUAL_KEY(scan)
                    } else {
                        VIRTUAL_KEY(0)
                    },
                    wScan: if use_vk { 0 } else { scan },
                    dwFlags: dw_flags,
                    time: 0,
                    dwExtraInfo: DUCKTAPE_EXTRA_INFO,
                },
            },
        });
    }
    st.held_local_keys.clear();
    unsafe {
        let _ = SendInput(&batch, std::mem::size_of::<INPUT>() as i32);
    }
}

fn transition_to_remote(st: &mut ThreadHookState, entry_x: i32, entry_y: i32) {
    st.shared.capturing.store(true, Ordering::Release);
    st.shared.remote_x.store(entry_x, Ordering::Release);
    st.shared.remote_y.store(entry_y, Ordering::Release);
    st.overshoot = 0;

    // Park local PC cursor cleanly at center of PC monitor so it doesn't accidentally interact
    let cx = (st.shared.pc_left.load(Ordering::Relaxed)
        + st.shared.pc_right.load(Ordering::Relaxed))
        / 2;
    let cy = (st.shared.pc_top.load(Ordering::Relaxed)
        + st.shared.pc_bottom.load(Ordering::Relaxed))
        / 2;
    st.park_x = cx;
    st.park_y = cy;
    st.last_warp_ignore_x = cx;
    st.last_warp_ignore_y = cy;
    st.ignore_next_warp = true;
    unsafe {
        let _ = SetCursorPos(cx, cy);
    }

    release_local_held_keys(st);
    register_raw_mouse(st.hwnd, true);
    let _ = st.producer.push(CapturedInputEvent::SwitchActive {
        active: true,
        entry_x,
        entry_y,
    });
}

fn transition_to_local(st: &mut ThreadHookState, return_x: i32, return_y: i32) {
    if !st.shared.capturing.swap(false, Ordering::AcqRel) {
        return;
    }
    register_raw_mouse(st.hwnd, false);
    st.overshoot = 0;
    st.last_warp_ignore_x = return_x;
    st.last_warp_ignore_y = return_y;
    st.ignore_next_warp = true;
    unsafe {
        let _ = SetCursorPos(return_x, return_y);
    }
    let _ = st.producer.push(CapturedInputEvent::ReleaseAll);
    let _ = st.producer.push(CapturedInputEvent::SwitchActive {
        active: false,
        entry_x: 0,
        entry_y: 0,
    });
}

fn handle_raw_motion(st: &mut ThreadHookState, dx: i32, dy: i32) {
    if !st.shared.capturing.load(Ordering::Acquire) {
        return;
    }
    let rw = st.shared.remote_w.load(Ordering::Relaxed).max(1);
    let rh = st.shared.remote_h.load(Ordering::Relaxed).max(1);
    let rx = st.shared.remote_x.load(Ordering::Relaxed) + dx;
    let ry = st.shared.remote_y.load(Ordering::Relaxed) + dy;

    let edge = MonitorEdge::from_u8(st.shared.edge_u8.load(Ordering::Relaxed))
        .unwrap_or(MonitorEdge::Right);
    let dead = st.shared.corner_deadzone.load(Ordering::Relaxed);
    let resist = st.shared.edge_resistance.load(Ordering::Relaxed);

    // Check opposite return edge back onto PC
    let hit_return = match edge {
        MonitorEdge::Right => rx < 0 && ry >= dead && ry <= rh - dead,
        MonitorEdge::Left => rx >= rw && ry >= dead && ry <= rh - dead,
        MonitorEdge::Bottom => ry < 0 && rx >= dead && rx <= rw - dead,
        MonitorEdge::Top => ry >= rh && rx >= dead && rx <= rw - dead,
    };

    if hit_return {
        let over = match edge {
            MonitorEdge::Right => -rx,
            MonitorEdge::Left => rx - (rw - 1),
            MonitorEdge::Bottom => -ry,
            MonitorEdge::Top => ry - (rh - 1),
        };
        st.overshoot += over.max(1);
        if st.overshoot >= resist {
            let pl = st.shared.pc_left.load(Ordering::Relaxed);
            let pt = st.shared.pc_top.load(Ordering::Relaxed);
            let pr = st.shared.pc_right.load(Ordering::Relaxed);
            let pb = st.shared.pc_bottom.load(Ordering::Relaxed);
            let pw = (pr - pl).max(1);
            let ph = (pb - pt).max(1);
            let (ret_x, ret_y) = match edge {
                MonitorEdge::Right => (pr - 12, pt + (ry.clamp(0, rh - 1) * ph) / rh),
                MonitorEdge::Left => (pl + 12, pt + (ry.clamp(0, rh - 1) * ph) / rh),
                MonitorEdge::Bottom => (pl + (rx.clamp(0, rw - 1) * pw) / rw, pb - 12),
                MonitorEdge::Top => (pl + (rx.clamp(0, rw - 1) * pw) / rw, pt + 12),
            };
            transition_to_local(st, ret_x, ret_y);
            return;
        }
    } else {
        st.overshoot = 0;
    }

    st.shared
        .remote_x
        .store(rx.clamp(0, rw - 1), Ordering::Relaxed);
    st.shared
        .remote_y
        .store(ry.clamp(0, rh - 1), Ordering::Relaxed);
    let _ = st.producer.push(CapturedInputEvent::Motion { dx, dy });
}

fn drain_raw_input(st: &mut ThreadHookState, lparam: LPARAM) {
    let mut size: u32 = 0;
    let hdr_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    unsafe {
        let hraw = HRAWINPUT(lparam.0 as *mut _);
        if windows::Win32::UI::Input::GetRawInputData(
            hraw,
            windows::Win32::UI::Input::RID_INPUT,
            None,
            &mut size,
            hdr_size,
        ) != 0
            || size == 0
        {
            return;
        }
        if st.raw_buf.len() < size as usize {
            st.raw_buf.resize(size as usize, 0);
        }
        if windows::Win32::UI::Input::GetRawInputData(
            hraw,
            windows::Win32::UI::Input::RID_INPUT,
            Some(st.raw_buf.as_mut_ptr().cast()),
            &mut size,
            hdr_size,
        ) != size
        {
            return;
        }
        let raw = &*(st.raw_buf.as_ptr().cast::<RAWINPUT>());
        if raw.header.dwType == RIM_TYPEMOUSE.0 && !raw.header.hDevice.0.is_null() {
            let m = raw.data.mouse;
            if (m.usFlags.0 & 1) == 0 && (m.lLastX != 0 || m.lLastY != 0) {
                handle_raw_motion(st, m.lLastX, m.lLastY);
            } else if (m.usFlags.0 & 1) != 0 {
                // Absolute HID (e.g. tablet/VM)
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
                let px = vx + (m.lLastX * vw) / 65535;
                let py = vy + (m.lLastY * vh) / 65535;
                let dx = px - st.park_x;
                let dy = py - st.park_y;
                if dx != 0 || dy != 0 {
                    handle_raw_motion(st, dx, dy);
                }
            }
        }
    }

    // Drain any buffered extra RAWINPUT messages so 1000Hz+ queues never lag
    let mut buf_bytes = st.raw_buf.len() as u32;
    let count = unsafe {
        GetRawInputBuffer(
            Some(st.raw_buf.as_mut_ptr().cast()),
            &mut buf_bytes,
            hdr_size,
        )
    };
    if count != u32::MAX && count > 0 {
        let mut ptr = st.raw_buf.as_ptr();
        for _ in 0..count {
            unsafe {
                let raw = &*(ptr.cast::<RAWINPUT>());
                if raw.header.dwType == RIM_TYPEMOUSE.0 && !raw.header.hDevice.0.is_null() {
                    let m = raw.data.mouse;
                    if (m.usFlags.0 & 1) == 0 && (m.lLastX != 0 || m.lLastY != 0) {
                        handle_raw_motion(st, m.lLastX, m.lLastY);
                    }
                }
                let step = ((raw.header.dwSize as usize) + 7) & !7;
                ptr = ptr.add(step);
            }
        }
    }
}

unsafe extern "system" fn low_level_mouse_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code < 0 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
    if (ms.flags & LLMHF_INJECTED) != 0 || ms.dwExtraInfo == DUCKTAPE_EXTRA_INFO {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }

    let swallow = HOOK_TLS.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(st) = borrow.as_mut() else {
            return false;
        };

        let msg = wparam.0 as u32;
        if st.shared.capturing.load(Ordering::Acquire) {
            match msg {
                WM_MOUSEMOVE => return true, // 2-instruction block! Deltas arrive via WM_INPUT.
                WM_LBUTTONDOWN => {
                    let _ = st.producer.push(CapturedInputEvent::MouseButton {
                        button: 1,
                        down: true,
                    });
                    return true;
                }
                WM_LBUTTONUP => {
                    let _ = st.producer.push(CapturedInputEvent::MouseButton {
                        button: 1,
                        down: false,
                    });
                    return true;
                }
                WM_RBUTTONDOWN => {
                    let _ = st.producer.push(CapturedInputEvent::MouseButton {
                        button: 2,
                        down: true,
                    });
                    return true;
                }
                WM_RBUTTONUP => {
                    let _ = st.producer.push(CapturedInputEvent::MouseButton {
                        button: 2,
                        down: false,
                    });
                    return true;
                }
                WM_MBUTTONDOWN => {
                    let _ = st.producer.push(CapturedInputEvent::MouseButton {
                        button: 3,
                        down: true,
                    });
                    return true;
                }
                WM_MBUTTONUP => {
                    let _ = st.producer.push(CapturedInputEvent::MouseButton {
                        button: 3,
                        down: false,
                    });
                    return true;
                }
                WM_XBUTTONDOWN | WM_XBUTTONUP => {
                    let hi = ((ms.mouseData >> 16) & 0xFFFF) as u16;
                    let button = if hi == 2 { 5 } else { 4 };
                    let _ = st.producer.push(CapturedInputEvent::MouseButton {
                        button,
                        down: msg == WM_XBUTTONDOWN,
                    });
                    return true;
                }
                WM_MOUSEWHEEL => {
                    let delta = ((ms.mouseData >> 16) & 0xFFFF) as i16;
                    let _ = st.producer.push(CapturedInputEvent::Wheel {
                        delta,
                        horizontal: false,
                    });
                    return true;
                }
                WM_MOUSEHWHEEL => {
                    let delta = ((ms.mouseData >> 16) & 0xFFFF) as i16;
                    let _ = st.producer.push(CapturedInputEvent::Wheel {
                        delta,
                        horizontal: true,
                    });
                    return true;
                }
                _ => return false,
            }
        }

        // Local Server mode: monitor edge crossing
        if msg == WM_MOUSEMOVE {
            if st.ignore_next_warp {
                st.ignore_next_warp = false;
                if (ms.pt.x - st.last_warp_ignore_x).abs() <= 4
                    && (ms.pt.y - st.last_warp_ignore_y).abs() <= 4
                {
                    return false;
                }
            }

            let lbtn_down = unsafe {
                (windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(
                    i32::from(VK_LBUTTON.0),
                ) as u16
                    & 0x8000)
                    != 0
            };
            let pl = st.shared.pc_left.load(Ordering::Relaxed);
            let pt = st.shared.pc_top.load(Ordering::Relaxed);
            let pr = st.shared.pc_right.load(Ordering::Relaxed);
            let pb = st.shared.pc_bottom.load(Ordering::Relaxed);
            let dead = st.shared.corner_deadzone.load(Ordering::Relaxed);
            let resist = st.shared.edge_resistance.load(Ordering::Relaxed);
            let edge = MonitorEdge::from_u8(st.shared.edge_u8.load(Ordering::Relaxed))
                .unwrap_or(MonitorEdge::Right);

            let at_edge = match edge {
                MonitorEdge::Right => {
                    ms.pt.x >= pr - 2 && ms.pt.y >= pt + dead && ms.pt.y <= pb - dead
                }
                MonitorEdge::Left => {
                    ms.pt.x <= pl + 1 && ms.pt.y >= pt + dead && ms.pt.y <= pb - dead
                }
                MonitorEdge::Bottom => {
                    ms.pt.y >= pb - 2 && ms.pt.x >= pl + dead && ms.pt.x <= pr - dead
                }
                MonitorEdge::Top => {
                    ms.pt.y <= pt + 1 && ms.pt.x >= pl + dead && ms.pt.x <= pr - dead
                }
            };

            let seamless = st.shared.seamless_window_mode.load(Ordering::Relaxed);
            if seamless {
                // Dragging an app window against the crossing edge teleports it into a native laptop window.
                if lbtn_down && st.shared.dragging_window.load(Ordering::Relaxed) {
                    if at_edge {
                        st.overshoot += 2;
                        if st.overshoot >= resist.max(16) {
                            st.overshoot = 0;
                            let up = [INPUT {
                                r#type: INPUT_MOUSE,
                                Anonymous: INPUT_0 {
                                    mi: MOUSEINPUT {
                                        dx: 0,
                                        dy: 0,
                                        mouseData: 0,
                                        dwFlags: MOUSEEVENTF_LEFTUP,
                                        time: 0,
                                        dwExtraInfo: DUCKTAPE_EXTRA_INFO,
                                    },
                                },
                            }];
                            unsafe {
                                let _ = SendInput(&up, std::mem::size_of::<INPUT>() as i32);
                            }
                            if let Some(cb) = st.on_signal.as_mut() {
                                cb(CaptureActionSignal::TeleportActiveWindow);
                            }
                        }
                    } else {
                        st.overshoot = 0;
                    }
                    return false;
                }
            } else {
                // Extended Monitor mode: yield the edge to Windows when MttVDD is actively hosting.
                let vdd_active = st.shared.vdd_present.load(Ordering::Relaxed)
                    && (!st.shared.edge_guard_empty_vdd.load(Ordering::Relaxed)
                        || (lbtn_down && st.shared.dragging_window.load(Ordering::Relaxed)));
                if vdd_active {
                    st.overshoot = 0;
                    return false;
                }
            }

            if at_edge {
                st.overshoot += 2;
                if st.overshoot >= resist {
                    let rw = st.shared.remote_w.load(Ordering::Relaxed).max(1);
                    let rh = st.shared.remote_h.load(Ordering::Relaxed).max(1);
                    let pw = (pr - pl).max(1);
                    let ph = (pb - pt).max(1);
                    let (ex, ey) = match edge {
                        MonitorEdge::Right => (4, ((ms.pt.y - pt).clamp(0, ph - 1) * rh) / ph),
                        MonitorEdge::Left => {
                            (rw - 5, ((ms.pt.y - pt).clamp(0, ph - 1) * rh) / ph)
                        }
                        MonitorEdge::Bottom => (((ms.pt.x - pl).clamp(0, pw - 1) * rw) / pw, 4),
                        MonitorEdge::Top => {
                            (((ms.pt.x - pl).clamp(0, pw - 1) * rw) / pw, rh - 5)
                        }
                    };
                    transition_to_remote(st, ex, ey);
                    return true;
                }
            } else {
                st.overshoot = 0;
            }
        }
        false
    });

    if swallow {
        LRESULT(1)
    } else {
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }
}

unsafe extern "system" fn low_level_key_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code < 0 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    if (kb.flags.0 & LLKHF_INJECTED.0) != 0 || kb.dwExtraInfo == DUCKTAPE_EXTRA_INFO {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }

    let msg = wparam.0 as u32;
    let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN || (kb.flags.0 & LLKHF_UP.0) == 0;
    let vk = kb.vkCode as u16;
    let (scan, mut flags) = if vk == VK_PAUSE.0 || vk == VK_NUMLOCK.0 || vk == VK_SNAPSHOT.0 {
        (vk, KEY_FLAG_USE_VK)
    } else {
        let mut ext = (kb.flags.0 & LLKHF_EXTENDED.0) != 0;
        // Normalize Shift extended bit so LShift/RShift never break Shift+/
        if vk == 0xA0 || vk == 0xA1 {
            ext = false;
        }
        let mut f = 0u8;
        if ext {
            f |= KEY_FLAG_EXTENDED;
        }
        ((kb.scanCode & 0xFF) as u16, f)
    };
    if vk == VK_LWIN.0 || vk == VK_RWIN.0 {
        flags |= KEY_FLAG_EXTENDED;
    }

    let swallow = HOOK_TLS.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(st) = borrow.as_mut() else {
            return false;
        };

        if !st.shared.capturing.load(Ordering::Acquire) {
            if down {
                if !st.held_local_keys.contains(&(scan, flags)) {
                    st.held_local_keys.push((scan, flags));
                }
            } else {
                st.held_local_keys.retain(|&k| k != (scan, flags));
            }
            return false;
        }

        let _ = st.producer.push(CapturedInputEvent::Key { scan, flags, down });
        true
    });

    if swallow {
        LRESULT(1)
    } else {
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }
}

unsafe extern "system" fn capture_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_INPUT => {
            HOOK_TLS.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut()
                    && let Some(st) = borrow.as_mut()
                {
                    drain_raw_input(st, lparam);
                }
            });
            LRESULT(0)
        }
        WM_HOTKEY => {
            HOOK_TLS.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut()
                    && let Some(st) = borrow.as_mut()
                {
                    match wparam.0 as i32 {
                        HOTKEY_PANIC_RELEASE => {
                            let mut pt = POINT::default();
                            unsafe {
                                let _ = GetCursorPos(&mut pt);
                            }
                            transition_to_local(st, pt.x, pt.y);
                        }
                        HOTKEY_TELEPORT_WIN => {
                            if let Some(cb) = st.on_signal.as_mut() {
                                cb(CaptureActionSignal::TeleportActiveWindow);
                            }
                        }
                        HOTKEY_TOGGLE_DISPLAY => {
                            if let Some(cb) = st.on_signal.as_mut() {
                                cb(CaptureActionSignal::ToggleNativeVsVdd);
                            }
                        }
                        _ => {}
                    }
                }
            });
            LRESULT(0)
        }
        WM_DUCK_RELEASE => {
            HOOK_TLS.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut()
                    && let Some(st) = borrow.as_mut()
                {
                    let cx = (st.shared.pc_left.load(Ordering::Relaxed)
                        + st.shared.pc_right.load(Ordering::Relaxed))
                        / 2;
                    let cy = (st.shared.pc_top.load(Ordering::Relaxed)
                        + st.shared.pc_bottom.load(Ordering::Relaxed))
                        / 2;
                    transition_to_local(st, cx, cy);
                }
            });
            LRESULT(0)
        }
        WM_DUCK_SET_ACTIVE => {
            let active = wparam.0 != 0;
            HOOK_TLS.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut()
                    && let Some(st) = borrow.as_mut()
                {
                    if active {
                        let rw = st.shared.remote_w.load(Ordering::Relaxed) / 2;
                        let rh = st.shared.remote_h.load(Ordering::Relaxed) / 2;
                        transition_to_remote(st, rw, rh);
                    } else {
                        let cx = (st.shared.pc_left.load(Ordering::Relaxed)
                            + st.shared.pc_right.load(Ordering::Relaxed))
                            / 2;
                        let cy = (st.shared.pc_top.load(Ordering::Relaxed)
                            + st.shared.pc_bottom.load(Ordering::Relaxed))
                            / 2;
                        transition_to_local(st, cx, cy);
                    }
                }
            });
            LRESULT(0)
        }
        WM_DUCK_QUIT | WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

struct HookDropGuard {
    mouse: HHOOK,
    key: HHOOK,
    hwnd: HWND,
    mmcss: Option<windows::Win32::Foundation::HANDLE>,
}

impl Drop for HookDropGuard {
    fn drop(&mut self) {
        register_raw_mouse(self.hwnd, false);
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_PANIC_RELEASE);
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_TELEPORT_WIN);
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_TOGGLE_DISPLAY);
            let _ = UnhookWindowsHookEx(self.mouse);
            let _ = UnhookWindowsHookEx(self.key);
            let _ = DestroyWindow(self.hwnd);
            if let Some(h) = self.mmcss.take() {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
        }
        push_tls(CapturedInputEvent::ReleaseAll);
        HOOK_TLS.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

pub fn spawn_capture_thread<F>(
    layout: CaptureLayout,
    producer: Producer<CapturedInputEvent>,
    on_signal: F,
) -> (CaptureHandle, std::thread::JoinHandle<()>)
where
    F: FnMut(CaptureActionSignal) + Send + 'static,
{
    let shared = Arc::new(SharedCaptureState::from_layout(&layout));
    let shared_clone = Arc::clone(&shared);
    let (tx_ready, rx_ready) = std::sync::mpsc::channel();

    let handle = std::thread::Builder::new()
        .name("ducktape-hook".into())
        .spawn(move || {
            unsafe {
                let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            }
            let wide_games: Vec<u16> = "Games\0".encode_utf16().collect();
            let mut task_idx = 0u32;
            let mmcss = unsafe {
                AvSetMmThreadCharacteristicsW(PCWSTR(wide_games.as_ptr()), &mut task_idx).ok()
            };

            let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
            let class_name: Vec<u16> = "DuckTapeHookWnd\0".encode_utf16().collect();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(capture_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            unsafe {
                RegisterClassW(&wc);
            }

            let hwnd = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR::null(),
                    Default::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    Some(hinst.into()),
                    None,
                )
                .expect("CreateWindowExW HWND_MESSAGE")
            };

            HOOK_TLS.with(|cell| {
                *cell.borrow_mut() = Some(ThreadHookState {
                    producer,
                    shared: Arc::clone(&shared_clone),
                    hwnd,
                    overshoot: 0,
                    park_x: 0,
                    park_y: 0,
                    last_warp_ignore_x: 0,
                    last_warp_ignore_y: 0,
                    ignore_next_warp: false,
                    held_local_keys: Vec::with_capacity(16),
                    raw_buf: vec![0u8; 1024],
                    on_signal: Some(Box::new(on_signal)),
                });
            });

            let hmod: HINSTANCE = hinst.into();
            let mouse_hook = unsafe {
                SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), Some(hmod), 0)
                    .expect("WH_MOUSE_LL")
            };
            let key_hook = unsafe {
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_key_proc), Some(hmod), 0)
                    .expect("WH_KEYBOARD_LL")
            };

            unsafe {
                let _ = RegisterHotKey(
                    Some(hwnd),
                    HOTKEY_PANIC_RELEASE,
                    MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT,
                    0x52, // 'R'
                );
                let _ = RegisterHotKey(
                    Some(hwnd),
                    HOTKEY_TELEPORT_WIN,
                    MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                    0x27, // Right arrow
                );
                let _ = RegisterHotKey(
                    Some(hwnd),
                    HOTKEY_TOGGLE_DISPLAY,
                    MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                    0x20, // Space
                );
            }

            let _guard = HookDropGuard {
                mouse: mouse_hook,
                key: key_hook,
                hwnd,
                mmcss,
            };

            let _ = tx_ready.send(CaptureHandle {
                hwnd,
                shared: shared_clone,
            });

            let mut msg = MSG::default();
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        })
        .expect("spawn capture thread");

    let cap = rx_ready.recv().expect("capture hwnd ready");
    (cap, handle)
}
