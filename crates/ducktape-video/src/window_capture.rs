use crate::watcher::get_window_bounds;
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND, RECT, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, HBITMAP, HDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
use windows::core::{Interface, factory};

#[derive(Clone, Debug)]
pub struct WindowFrame {
    pub width: u16,
    pub height: u16,
    pub origin_x: i32,
    pub origin_y: i32,
    pub bgra: Vec<u8>,
}

pub enum WindowCaptureTick {
    Frame(WindowFrame),
    Unchanged,
}

fn ensure_winrt_init() -> Result<(), String> {
    if let Err(e) = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
        && e.code() != RPC_E_CHANGED_MODE
    {
        return Err(format!("RoInitialize: {e}"));
    }
    Ok(())
}

/// Return `(raw_rect_from_GetWindowRect, visible_ext_rect)` with `ext` clamped inside `raw`.
pub fn window_frame_rects(hwnd: HWND) -> Option<(RECT, RECT)> {
    let mut raw = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut raw) }.is_err() {
        raw = get_window_bounds(hwnd)?;
    }
    let ext = get_window_bounds(hwnd).unwrap_or(raw);
    let clamped_ext = RECT {
        left: ext.left.clamp(raw.left, raw.right.saturating_sub(2).max(raw.left)),
        top: ext.top.clamp(raw.top, raw.bottom.saturating_sub(2).max(raw.top)),
        right: ext.right.clamp(raw.left + 2, raw.right.max(raw.left + 2)),
        bottom: ext.bottom.clamp(raw.top + 2, raw.bottom.max(raw.top + 2)),
    };
    Some((raw, clamped_ext))
}

pub struct WgcWindowCapturer {
    hwnd: HWND,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
    _item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    staging: Option<ID3D11Texture2D>,
    staging_dims: (u32, u32),
    pool_size: SizeInt32,
    cpu_buf: Vec<u8>,
}

unsafe impl Send for WgcWindowCapturer {}

impl WgcWindowCapturer {
    pub fn new(hwnd_raw: isize) -> Result<Self, String> {
        ensure_winrt_init()?;
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let (_, ext) = window_frame_rects(hwnd).ok_or("target window bounds unavailable")?;
        let init_w = (ext.right - ext.left).clamp(64, 3840);
        let init_h = (ext.bottom - ext.top).clamp(64, 2160);

        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice WGC: {e}"))?;
        }
        let device = device.ok_or("missing D3D11 device for WGC")?;
        let context = context.ok_or("missing D3D11 context for WGC")?;

        let dxgi_dev: IDXGIDevice = device
            .cast()
            .map_err(|e| format!("cast IDXGIDevice: {e}"))?;
        let winrt_insp = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev) }
            .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice: {e}"))?;
        let winrt_device: IDirect3DDevice = winrt_insp
            .cast()
            .map_err(|e| format!("cast IDirect3DDevice: {e}"))?;

        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| format!("IGraphicsCaptureItemInterop factory: {e}"))?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
            .map_err(|e| format!("CreateForWindow: {e}"))?;

        let item_sz = item.Size().unwrap_or(SizeInt32 {
            Width: init_w,
            Height: init_h,
        });
        let pool_size = SizeInt32 {
            Width: item_sz.Width.clamp(64, 3840),
            Height: item_sz.Height.clamp(64, 2160),
        };

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            pool_size,
        )
        .map_err(|e| format!("CreateFreeThreaded: {e}"))?;

        let session = frame_pool
            .CreateCaptureSession(&item)
            .map_err(|e| format!("CreateCaptureSession: {e}"))?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        session
            .StartCapture()
            .map_err(|e| format!("StartCapture: {e}"))?;

        Ok(Self {
            hwnd,
            device,
            context,
            winrt_device,
            _item: item,
            frame_pool,
            session,
            staging: None,
            staging_dims: (0, 0),
            pool_size,
            cpu_buf: Vec::new(),
        })
    }

    pub fn capture_latest(&mut self) -> Result<WindowCaptureTick, String> {
        let mut latest: Option<Direct3D11CaptureFrame> = None;
        while let Ok(frame) = self.frame_pool.TryGetNextFrame() {
            if let Some(prev) = latest.replace(frame) {
                let _ = prev.Close();
            }
        }
        let Some(frame) = latest else {
            return Ok(WindowCaptureTick::Unchanged);
        };

        let csize = frame.ContentSize().unwrap_or(self.pool_size);
        let surface = frame.Surface().map_err(|e| format!("frame.Surface: {e}"))?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .map_err(|e| format!("cast IDirect3DDxgiInterfaceAccess: {e}"))?;
        let tex: ID3D11Texture2D = unsafe { access.GetInterface() }
            .map_err(|e| format!("GetInterface ID3D11Texture2D: {e}"))?;

        let mut tdesc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut tdesc) };

        if self.staging.is_none() || self.staging_dims != (tdesc.Width, tdesc.Height) {
            let st_desc = D3D11_TEXTURE2D_DESC {
                Width: tdesc.Width,
                Height: tdesc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut st = None;
            unsafe {
                self.device
                    .CreateTexture2D(&st_desc, None, Some(&mut st))
                    .map_err(|e| format!("CreateTexture2D WGC staging: {e}"))?;
            }
            self.staging = st;
            self.staging_dims = (tdesc.Width, tdesc.Height);
        }

        let staging = self.staging.as_ref().ok_or("missing WGC staging texture")?;
        let content_w = (csize.Width.max(2) as u32).min(tdesc.Width) as i32;
        let content_h = (csize.Height.max(2) as u32).min(tdesc.Height) as i32;

        let (origin_x, origin_y, off_x, off_y, out_w, out_h) =
            if let Some((raw, ext)) = window_frame_rects(self.hwnd) {
                let raw_w = (raw.right - raw.left).max(2);
                let raw_h = (raw.bottom - raw.top).max(2);
                let ext_w = (ext.right - ext.left).max(2);
                let ext_h = (ext.bottom - ext.top).max(2);
                let pad_l = (ext.left - raw.left).max(0);
                let pad_t = (ext.top - raw.top).max(0);

                if (content_w - ext_w).abs() <= 2 && (content_h - ext_h).abs() <= 2 {
                    (
                        ext.left,
                        ext.top,
                        0usize,
                        0usize,
                        content_w.clamp(2, 3840) as u16,
                        content_h.clamp(2, 2160) as u16,
                    )
                } else if (content_w - raw_w).abs() <= 2
                    && (content_h - raw_h).abs() <= 2
                    && pad_l + ext_w <= content_w
                    && pad_t + ext_h <= content_h
                {
                    (
                        ext.left,
                        ext.top,
                        pad_l as usize,
                        pad_t as usize,
                        ext_w.clamp(2, 3840) as u16,
                        ext_h.clamp(2, 2160) as u16,
                    )
                } else {
                    (
                        ext.left,
                        ext.top,
                        0usize,
                        0usize,
                        content_w.clamp(2, 3840) as u16,
                        content_h.clamp(2, 2160) as u16,
                    )
                }
            } else {
                (
                    0,
                    0,
                    0usize,
                    0usize,
                    content_w.clamp(2, 3840) as u16,
                    content_h.clamp(2, 2160) as u16,
                )
            };

        let out_stride = usize::from(out_w) * 4;
        self.cpu_buf.resize(usize::from(out_h) * out_stride, 0);

        unsafe {
            self.context.CopyResource(staging, &tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map WGC staging: {e}"))?;
            let src_base = mapped.pData.cast::<u8>();
            let src_pitch = mapped.RowPitch as usize;
            let src_x_bytes = off_x * 4;
            for row in 0..usize::from(out_h) {
                let src_row = std::slice::from_raw_parts(
                    src_base.add((off_y + row) * src_pitch + src_x_bytes),
                    out_stride,
                );
                let dst_off = row * out_stride;
                self.cpu_buf[dst_off..dst_off + out_stride].copy_from_slice(src_row);
            }
            self.context.Unmap(staging, 0);
        }

        let _ = frame.Close();

        if csize.Width > 0
            && csize.Height > 0
            && (csize.Width != self.pool_size.Width || csize.Height != self.pool_size.Height)
        {
            let next_sz = SizeInt32 {
                Width: csize.Width.clamp(64, 3840),
                Height: csize.Height.clamp(64, 2160),
            };
            if self
                .frame_pool
                .Recreate(
                    &self.winrt_device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    next_sz,
                )
                .is_ok()
            {
                self.pool_size = next_sz;
            }
        }

        Ok(WindowCaptureTick::Frame(WindowFrame {
            width: out_w,
            height: out_h,
            origin_x,
            origin_y,
            bgra: self.cpu_buf.clone(),
        }))
    }
}

impl Drop for WgcWindowCapturer {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

/// DWM-cropped `PrintWindow(PW_RENDERFULLCONTENT)` capturer using raw window bounds and tight
/// `DWMWA_EXTENDED_FRAME_BOUNDS` cropping (zero invisible shadow border offset).
pub struct PrintWindowCapturer {
    hwnd: HWND,
    mem_dc: HDC,
    bmp: HBITMAP,
    bits: *mut u8,
    raw_w: u16,
    raw_h: u16,
    out_bgra: Vec<u8>,
    prev_bgra: Vec<u8>,
}

unsafe impl Send for PrintWindowCapturer {}

impl PrintWindowCapturer {
    pub fn new(hwnd_raw: isize) -> Result<Self, String> {
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let (raw, _) = window_frame_rects(hwnd).ok_or("cannot get window bounds")?;
        let raw_w = (raw.right - raw.left).clamp(64, 3840) as u16;
        let raw_h = (raw.bottom - raw.top).clamp(64, 2160) as u16;
        Self::alloc_for_size(hwnd, raw_w, raw_h)
    }

    fn alloc_for_size(hwnd: HWND, raw_w: u16, raw_h: u16) -> Result<Self, String> {
        unsafe {
            let mem_dc = CreateCompatibleDC(None);
            if mem_dc.is_invalid() {
                return Err("CreateCompatibleDC failed".into());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: i32::from(raw_w),
                    biHeight: -i32::from(raw_h),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| {
                    let _ = DeleteDC(mem_dc);
                    format!("CreateDIBSection: {e}")
                })?;
            SelectObject(mem_dc, bmp.into());
            Ok(Self {
                hwnd,
                mem_dc,
                bmp,
                bits: bits.cast::<u8>(),
                raw_w,
                raw_h,
                out_bgra: Vec::new(),
                prev_bgra: Vec::new(),
            })
        }
    }

    pub fn capture_latest(&mut self) -> Result<WindowCaptureTick, String> {
        let (raw, ext) = window_frame_rects(self.hwnd).ok_or("window closed")?;
        let cur_raw_w = (raw.right - raw.left).clamp(64, 3840) as u16;
        let cur_raw_h = (raw.bottom - raw.top).clamp(64, 2160) as u16;
        if cur_raw_w != self.raw_w || cur_raw_h != self.raw_h {
            let prev = std::mem::take(&mut self.prev_bgra);
            *self = Self::alloc_for_size(self.hwnd, cur_raw_w, cur_raw_h)?;
            let _ = prev;
        }

        unsafe {
            if !PrintWindow(self.hwnd, self.mem_dc, PRINT_WINDOW_FLAGS(2)).as_bool() {
                return Err("PrintWindow failed (window closed or protected)".into());
            }
        }

        let off_x = (ext.left - raw.left).clamp(0, i32::from(self.raw_w) - 2) as usize;
        let off_y = (ext.top - raw.top).clamp(0, i32::from(self.raw_h) - 2) as usize;
        let out_w = (ext.right - ext.left)
            .clamp(2, i32::from(self.raw_w) - off_x as i32) as u16;
        let out_h = (ext.bottom - ext.top)
            .clamp(2, i32::from(self.raw_h) - off_y as i32) as u16;

        let raw_stride = usize::from(self.raw_w) * 4;
        let out_stride = usize::from(out_w) * 4;
        let raw_len = raw_stride * usize::from(self.raw_h);
        let raw_slice = unsafe { std::slice::from_raw_parts(self.bits, raw_len) };

        self.out_bgra.resize(out_stride * usize::from(out_h), 0);
        for row in 0..usize::from(out_h) {
            let src_off = (off_y + row) * raw_stride + off_x * 4;
            let dst_off = row * out_stride;
            self.out_bgra[dst_off..dst_off + out_stride]
                .copy_from_slice(&raw_slice[src_off..src_off + out_stride]);
        }

        if self.prev_bgra.len() == self.out_bgra.len() && self.prev_bgra == self.out_bgra {
            return Ok(WindowCaptureTick::Unchanged);
        }
        self.prev_bgra.resize(self.out_bgra.len(), 0);
        self.prev_bgra.copy_from_slice(&self.out_bgra);

        Ok(WindowCaptureTick::Frame(WindowFrame {
            width: out_w,
            height: out_h,
            origin_x: ext.left,
            origin_y: ext.top,
            bgra: self.out_bgra.clone(),
        }))
    }
}

impl Drop for PrintWindowCapturer {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

enum CapturerInner {
    Wgc {
        cap: WgcWindowCapturer,
        started_at: Instant,
        got_first_frame: bool,
    },
    PrintWindow(PrintWindowCapturer),
}

pub struct WindowCapturer {
    hwnd: isize,
    inner: CapturerInner,
}

impl WindowCapturer {
    pub fn new(hwnd_raw: isize) -> Result<Self, String> {
        if let Ok(cap) = WgcWindowCapturer::new(hwnd_raw) {
            return Ok(Self {
                hwnd: hwnd_raw,
                inner: CapturerInner::Wgc {
                    cap,
                    started_at: Instant::now(),
                    got_first_frame: false,
                },
            });
        }
        let pw = PrintWindowCapturer::new(hwnd_raw)?;
        Ok(Self {
            hwnd: hwnd_raw,
            inner: CapturerInner::PrintWindow(pw),
        })
    }

    pub fn backend_name(&self) -> &'static str {
        match &self.inner {
            CapturerInner::Wgc { .. } => "WGC",
            CapturerInner::PrintWindow(_) => "PrintWindow",
        }
    }

    pub fn capture_latest(&mut self) -> Result<WindowCaptureTick, String> {
        let fallback = match &mut self.inner {
            CapturerInner::Wgc {
                cap,
                started_at,
                got_first_frame,
            } => match cap.capture_latest() {
                Ok(WindowCaptureTick::Frame(f)) => {
                    *got_first_frame = true;
                    return Ok(WindowCaptureTick::Frame(f));
                }
                Ok(WindowCaptureTick::Unchanged) => {
                    !*got_first_frame && started_at.elapsed() >= Duration::from_millis(600)
                }
                Err(_) => true,
            },
            CapturerInner::PrintWindow(pw) => return pw.capture_latest(),
        };

        if fallback {
            let mut pw = PrintWindowCapturer::new(self.hwnd)?;
            let tick = pw.capture_latest();
            self.inner = CapturerInner::PrintWindow(pw);
            return tick;
        }
        Ok(WindowCaptureTick::Unchanged)
    }
}
