use std::cell::RefCell;
use std::ffi::c_void;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DYNAMIC, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_DESC, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_DISCARD,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory1,
    IDXGISwapChain, IDXGISwapChain2,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, InvalidateRect, SRCCOPY, StretchDIBits,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    HWND_NOTOPMOST, HWND_TOPMOST, MSG, PeekMessageW, PM_REMOVE, RegisterClassW, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowWindow,
    TranslateMessage, WM_APP, WM_ERASEBKGND, WM_PAINT, WNDCLASSW, WS_EX_APPWINDOW,
    WS_OVERLAPPEDWINDOW, WS_POPUP,
};
use windows::core::{Interface, PCWSTR};

const WM_DUCK_PRESENT: u32 = WM_APP + 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenterTier {
    D3d11FlipDiscard,
    D3d11Discard,
    GdiFallback,
}

struct SharedCanvas {
    width: u16,
    height: u16,
    bgra: Vec<u8>,
}

thread_local! {
    static VIEWER_CANVAS: RefCell<Option<SharedCanvas>> = const { RefCell::new(None) };
}

pub struct ProjectionViewer {
    hwnd: HWND,
    tier: PresenterTier,
    device: Option<ID3D11Device>,
    context: Option<ID3D11DeviceContext>,
    swap_chain: Option<IDXGISwapChain>,
    swap_flags: u32,
    staging_bgra: Option<ID3D11Texture2D>,
    rtv: Option<ID3D11RenderTargetView>,
    visible: bool,
    borderless: bool,
    target_rect: RECT,
    tex_w: u16,
    tex_h: u16,
}

impl ProjectionViewer {
    pub fn create(target_rect: RECT, flip_discard_safe: bool) -> Result<Self, String> {
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let cls_name: Vec<u16> = "DuckTapeViewerWnd\0".encode_utf16().collect();
        let title: Vec<u16> = "DuckTape — Second Monitor\0".encode_utf16().collect();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(viewer_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(cls_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }

        let w = (target_rect.right - target_rect.left).max(320);
        let h = (target_rect.bottom - target_rect.top).max(240);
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

        let mut viewer = Self {
            hwnd,
            tier: PresenterTier::GdiFallback,
            device: None,
            context: None,
            swap_chain: None,
            swap_flags: 0,
            staging_bgra: None,
            rtv: None,
            visible: false,
            borderless: true,
            target_rect,
            tex_w: 0,
            tex_h: 0,
        };
        viewer.init_graphics(w as u16, h as u16, flip_discard_safe);
        Ok(viewer)
    }

    pub fn tier(&self) -> PresenterTier {
        self.tier
    }

    fn init_graphics(&mut self, w: u16, h: u16, flip_discard_safe: bool) {
        let levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        unsafe {
            let mut dev: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            let hr = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            );
            if hr.is_err() {
                let _ = D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                );
            }

            let (Some(device), Some(context)) = (dev, ctx) else {
                self.tier = PresenterTier::GdiFallback;
                return;
            };

            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                self.tier = PresenterTier::GdiFallback;
                return;
            };

            // Try FLIP_DISCARD on WDDM 2.0+ (Tier 1), else DISCARD (Tier 2), else GDI (Tier 3)
            let attempts = if flip_discard_safe {
                [
                    (
                        DXGI_SWAP_EFFECT_FLIP_DISCARD,
                        2u32,
                        DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
                        PresenterTier::D3d11FlipDiscard,
                    ),
                    (DXGI_SWAP_EFFECT_DISCARD, 1u32, 0u32, PresenterTier::D3d11Discard),
                ]
            } else {
                [
                    (DXGI_SWAP_EFFECT_DISCARD, 1u32, 0u32, PresenterTier::D3d11Discard),
                    (DXGI_SWAP_EFFECT_DISCARD, 1u32, 0u32, PresenterTier::D3d11Discard),
                ]
            };

            for (effect, buf_cnt, flags, tier) in attempts {
                let sc_desc = DXGI_SWAP_CHAIN_DESC {
                    BufferDesc: DXGI_MODE_DESC {
                        Width: u32::from(w),
                        Height: u32::from(h),
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        ..Default::default()
                    },
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: buf_cnt,
                    OutputWindow: self.hwnd,
                    Windowed: true.into(),
                    SwapEffect: effect,
                    Flags: flags,
                };
                let mut sc: Option<IDXGISwapChain> = None;
                if factory.CreateSwapChain(&device, &sc_desc, &mut sc).is_ok()
                    && let Some(swap_chain) = sc
                {
                    if tier == PresenterTier::D3d11FlipDiscard
                        && let Ok(sc2) = swap_chain.cast::<IDXGISwapChain2>()
                    {
                        let _ = sc2.SetMaximumFrameLatency(1);
                    }
                    self.tier = tier;
                    self.device = Some(device);
                    self.context = Some(context);
                    self.swap_chain = Some(swap_chain);
                    self.swap_flags = flags;
                    self.tex_w = 0;
                    self.tex_h = 0;
                    return;
                }
            }
            self.tier = PresenterTier::GdiFallback;
        }
    }

    pub fn set_visible(&mut self, show: bool, title: Option<&str>) {
        if let Some(t) = title {
            let full: Vec<u16> = format!("DuckTape — {t}\0").encode_utf16().collect();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                    self.hwnd,
                    PCWSTR(full.as_ptr()),
                );
            }
        }
        if show == self.visible {
            return;
        }
        self.visible = show;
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
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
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
            }
        }
    }

    pub fn set_borderless(&mut self, borderless: bool) {
        if self.borderless == borderless {
            return;
        }
        self.borderless = borderless;
        unsafe {
            let style = if borderless {
                WS_POPUP.0
            } else {
                WS_OVERLAPPEDWINDOW.0
            };
            windows::Win32::UI::WindowsAndMessaging::SetWindowLongW(
                self.hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWL_STYLE,
                style as i32,
            );
            let w = (self.target_rect.right - self.target_rect.left).max(320);
            let h = (self.target_rect.bottom - self.target_rect.top).max(240);
            if borderless {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    self.target_rect.left,
                    self.target_rect.top,
                    w,
                    h,
                    SWP_NOACTIVATE,
                );
            } else {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    self.target_rect.left + 80,
                    self.target_rect.top + 60,
                    (w * 4) / 5,
                    (h * 4) / 5,
                    SWP_NOACTIVATE,
                );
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

    /// Present latest BGRA frame onto the laptop viewer window.
    pub fn present_bgra(
        &mut self,
        w: u16,
        h: u16,
        bgra: &[u8],
        cursor_x: i16,
        cursor_y: i16,
        draw_cursor: bool,
    ) {
        if !self.visible || w == 0 || h == 0 {
            return;
        }
        VIEWER_CANVAS.with(|cell| {
            let mut bgra_copy = bgra.to_vec();
            if draw_cursor && cursor_x >= 0 && cursor_y >= 0 {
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
                            bgra_copy[off] = 20;
                            bgra_copy[off + 1] = 20;
                            bgra_copy[off + 2] = 20;
                            bgra_copy[off + 3] = 255;
                        } else {
                            bgra_copy[off] = 43;
                            bgra_copy[off + 1] = 210;
                            bgra_copy[off + 2] = 255;
                            bgra_copy[off + 3] = 255;
                        }
                    }
                }
            }
            *cell.borrow_mut() = Some(SharedCanvas {
                width: w,
                height: h,
                bgra: bgra_copy,
            });
        });

        match self.tier {
            PresenterTier::D3d11FlipDiscard | PresenterTier::D3d11Discard => {
                if self.present_d3d11(w, h, bgra, cursor_x, cursor_y, draw_cursor).is_err() {
                    self.tier = PresenterTier::GdiFallback;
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

    fn present_d3d11(
        &mut self,
        w: u16,
        h: u16,
        bgra: &[u8],
        cursor_x: i16,
        cursor_y: i16,
        draw_cursor: bool,
    ) -> Result<(), String> {
        let device = self.device.as_ref().ok_or("no device")?;
        let context = self.context.as_ref().ok_or("no context")?;
        let sc = self.swap_chain.as_ref().ok_or("no swapchain")?;

        if self.tex_w != w || self.tex_h != h || self.staging_bgra.is_none() {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: u32::from(w),
                Height: u32::from(h),
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
            };
            let mut tex = None;
            unsafe {
                device
                    .CreateTexture2D(&desc, None, Some(&mut tex))
                    .map_err(|e| format!("staging tex: {e}"))?;
            }
            self.staging_bgra = tex;
            self.tex_w = w;
            self.tex_h = h;
            let _ = unsafe {
                sc.ResizeBuffers(
                    0,
                    u32::from(w),
                    u32::from(h),
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_SWAP_CHAIN_FLAG(self.swap_flags as i32),
                )
            };
        }

        let staging = self.staging_bgra.as_ref().ok_or("missing staging")?;
        unsafe {
            let backbuf: ID3D11Texture2D = sc.GetBuffer(0).map_err(|e| format!("GetBuffer: {e}"))?;
            let mut bb_desc = D3D11_TEXTURE2D_DESC::default();
            backbuf.GetDesc(&mut bb_desc);
            if bb_desc.Width != u32::from(w) || bb_desc.Height != u32::from(h) {
                return Err("swapchain backbuffer size mismatch".into());
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(staging, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|e| format!("Map: {e}"))?;
            let row_bytes = usize::from(w) * 4;
            let dst_base = mapped.pData.cast::<u8>();
            let pitch = mapped.RowPitch as usize;
            for row in 0..usize::from(h) {
                let s_off = row * row_bytes;
                let dst = std::slice::from_raw_parts_mut(dst_base.add(row * pitch), row_bytes);
                dst.copy_from_slice(&bgra[s_off..s_off + row_bytes]);
            }
            // Stamp zero-latency local cursor marker directly onto mapped surface if enabled
            if draw_cursor && cursor_x >= 0 && cursor_y >= 0 {
                let cx = (cursor_x as usize).min(usize::from(w).saturating_sub(1));
                let cy = (cursor_y as usize).min(usize::from(h).saturating_sub(1));
                for dy in 0..10usize {
                    if cy + dy >= usize::from(h) {
                        break;
                    }
                    for dx in 0..=dy.min(8) {
                        if cx + dx >= usize::from(w) {
                            break;
                        }
                        let p = dst_base.add((cy + dy) * pitch + (cx + dx) * 4);
                        if dx == 0 || dx == dy || dy == 9 {
                            *p = 20;
                            *p.add(1) = 20;
                            *p.add(2) = 20;
                            *p.add(3) = 255;
                        } else {
                            *p = 43;
                            *p.add(1) = 210;
                            *p.add(2) = 255;
                            *p.add(3) = 255; // DuckTape yellow cursor!
                        }
                    }
                }
            }
            context.Unmap(staging, 0);
            context.CopyResource(&backbuf, staging);
            let _ = sc.Present(0, DXGI_PRESENT(0));
        }
        Ok(())
    }
}

impl Drop for ProjectionViewer {
    fn drop(&mut self) {
        self.rtv = None;
        self.staging_bgra = None;
        self.swap_chain = None;
        self.context = None;
        self.device = None;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        VIEWER_CANVAS.with(|cell| {
            *cell.borrow_mut() = None;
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
        WM_PAINT | WM_DUCK_PRESENT => {
            let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
            let hdc = unsafe { windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps) };
            let mut client = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut client);
            }
            VIEWER_CANVAS.with(|cell| {
                if let Ok(b) = cell.try_borrow()
                    && let Some(c) = b.as_ref()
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
