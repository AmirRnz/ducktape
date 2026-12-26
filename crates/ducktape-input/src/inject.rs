use ducktape_net::input_transport::InjectCommand;
use ducktape_protocol::{KEY_FLAG_EXTENDED, KEY_FLAG_USE_VK};
use std::collections::HashSet;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_MOVE_NOCOALESCE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

pub const DUCKTAPE_EXTRA_INFO: usize = 0x4455_434B;

pub struct InputInjector {
    batch: Vec<INPUT>,
    held_keys: HashSet<(u16, u8)>,
    held_buttons: u8,
    dpi_initialized: bool,
}

impl Default for InputInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl InputInjector {
    pub fn new() -> Self {
        Self {
            batch: Vec::with_capacity(32),
            held_keys: HashSet::with_capacity(16),
            held_buttons: 0,
            dpi_initialized: false,
        }
    }

    pub fn ensure_dpi(&mut self) {
        if !self.dpi_initialized {
            unsafe {
                let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            }
            self.dpi_initialized = true;
        }
    }

    #[inline]
    fn abs_coords(x: i32, y: i32) -> (i32, i32) {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2);
            let half = i64::from(vw - 1) / 2;
            let half_y = i64::from(vh - 1) / 2;
            let nx = ((i64::from(x - vx) * 65535 + half) / i64::from(vw - 1)).clamp(0, 65535) as i32;
            let ny = ((i64::from(y - vy) * 65535 + half_y) / i64::from(vh - 1)).clamp(0, 65535) as i32;
            (nx, ny)
        }
    }

    pub fn has_held_buttons(&self) -> bool {
        self.held_buttons != 0
    }

    fn push_mouse(&mut self, mi: MOUSEINPUT) {
        self.batch.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi },
        });
    }

    fn push_key(&mut self, ki: KEYBDINPUT) {
        self.batch.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        });
    }

    fn make_key_input(scan: u16, flags: u8, down: bool) -> KEYBDINPUT {
        let use_vk = (flags & KEY_FLAG_USE_VK) != 0;
        let ext = (flags & KEY_FLAG_EXTENDED) != 0;
        let mut dw_flags = if down {
            Default::default()
        } else {
            KEYEVENTF_KEYUP
        };
        if !use_vk {
            dw_flags |= KEYEVENTF_SCANCODE;
        }
        if ext {
            dw_flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if use_vk {
            KEYBDINPUT {
                wVk: VIRTUAL_KEY(scan),
                wScan: 0,
                dwFlags: dw_flags,
                time: 0,
                dwExtraInfo: DUCKTAPE_EXTRA_INFO,
            }
        } else {
            KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scan,
                dwFlags: dw_flags,
                time: 0,
                dwExtraInfo: DUCKTAPE_EXTRA_INFO,
            }
        }
    }

    fn append_release_all(&mut self) {
        let keys: Vec<(u16, u8)> = self.held_keys.drain().collect();
        for (scan, flags) in keys {
            self.push_key(Self::make_key_input(scan, flags, false));
        }
        for b in 1..=5u8 {
            let bit = 1u8 << (b - 1);
            if (self.held_buttons & bit) != 0 {
                self.held_buttons &= !bit;
                let (dw_flags, mouse_data) = button_flags(b, false);
                self.push_mouse(MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: mouse_data,
                    dwFlags: dw_flags,
                    time: 0,
                    dwExtraInfo: DUCKTAPE_EXTRA_INFO,
                });
            }
        }
    }

    /// Execute a slice of `InjectCommand`s in a single batched `SendInput` transition.
    /// Never spin-loops if `SendInput == 0` (e.g., over an elevated UIPI window).
    pub fn execute_batch(&mut self, cmds: &[InjectCommand]) -> u32 {
        self.ensure_dpi();
        self.batch.clear();

        for &cmd in cmds {
            match cmd {
                InjectCommand::MoveAbs { x, y } => {
                    let (nx, ny) = Self::abs_coords(x, y);
                    self.push_mouse(MOUSEINPUT {
                        dx: nx,
                        dy: ny,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE
                            | MOUSEEVENTF_ABSOLUTE
                            | MOUSEEVENTF_VIRTUALDESK
                            | MOUSEEVENTF_MOVE_NOCOALESCE,
                        time: 0,
                        dwExtraInfo: DUCKTAPE_EXTRA_INFO,
                    });
                }
                InjectCommand::MoveRel { dx, dy } => {
                    self.push_mouse(MOUSEINPUT {
                        dx,
                        dy,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE,
                        time: 0,
                        dwExtraInfo: DUCKTAPE_EXTRA_INFO,
                    });
                }
                InjectCommand::Key { scan, flags, down } => {
                    if down {
                        self.held_keys.insert((scan, flags));
                    } else {
                        self.held_keys.remove(&(scan, flags));
                    }
                    self.push_key(Self::make_key_input(scan, flags, down));
                }
                InjectCommand::MouseButton {
                    button,
                    down,
                    x,
                    y,
                    abs,
                } => {
                    if (1..=5).contains(&button) {
                        let bit = 1u8 << (button - 1);
                        if down {
                            self.held_buttons |= bit;
                        } else {
                            self.held_buttons &= !bit;
                        }
                    }
                    let (btn_flags, mouse_data) = button_flags(button, down);
                    if abs {
                        let (nx, ny) = Self::abs_coords(x, y);
                        self.push_mouse(MOUSEINPUT {
                            dx: nx,
                            dy: ny,
                            mouseData: mouse_data,
                            dwFlags: MOUSEEVENTF_MOVE
                                | MOUSEEVENTF_ABSOLUTE
                                | MOUSEEVENTF_VIRTUALDESK
                                | btn_flags,
                            time: 0,
                            dwExtraInfo: DUCKTAPE_EXTRA_INFO,
                        });
                    } else {
                        self.push_mouse(MOUSEINPUT {
                            dx: 0,
                            dy: 0,
                            mouseData: mouse_data,
                            dwFlags: btn_flags,
                            time: 0,
                            dwExtraInfo: DUCKTAPE_EXTRA_INFO,
                        });
                    }
                }
                InjectCommand::Wheel { delta, horizontal } => {
                    let dw_flags = if horizontal {
                        MOUSEEVENTF_HWHEEL
                    } else {
                        MOUSEEVENTF_WHEEL
                    };
                    self.push_mouse(MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: delta as i32 as u32,
                        dwFlags: dw_flags,
                        time: 0,
                        dwExtraInfo: DUCKTAPE_EXTRA_INFO,
                    });
                }
                InjectCommand::ReleaseAll => {
                    self.append_release_all();
                }
                InjectCommand::ActiveChanged(false) => {
                    self.append_release_all();
                }
                InjectCommand::ActiveChanged(true) => {}
            }
        }

        if self.batch.is_empty() {
            return 0;
        }
        unsafe { SendInput(&self.batch, std::mem::size_of::<INPUT>() as i32) }
    }

    pub fn release_all(&mut self) {
        self.batch.clear();
        self.append_release_all();
        if !self.batch.is_empty() {
            unsafe {
                let _ = SendInput(&self.batch, std::mem::size_of::<INPUT>() as i32);
            }
        }
    }
}

impl Drop for InputInjector {
    fn drop(&mut self) {
        self.release_all();
    }
}

#[inline]
fn button_flags(
    button: u8,
    down: bool,
) -> (
    windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    u32,
) {
    match (button, down) {
        (1, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (1, false) => (MOUSEEVENTF_LEFTUP, 0),
        (2, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (2, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (3, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (3, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (4, true) => (MOUSEEVENTF_XDOWN, 1),
        (4, false) => (MOUSEEVENTF_XUP, 1),
        (5, true) => (MOUSEEVENTF_XDOWN, 2),
        (5, false) => (MOUSEEVENTF_XUP, 2),
        _ => (MOUSEEVENTF_LEFTUP, 0),
    }
}
