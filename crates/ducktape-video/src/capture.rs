use crate::ducktile::{MoveRectOp, TileRect};
use crate::watcher::get_window_bounds;
use std::ffi::c_void;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_MOVE_RECT, DXGI_OUTDUPL_POINTER_SHAPE_INFO, IDXGIFactory1,
    IDXGIOutput1, IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, HBITMAP, HDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::core::Interface;

#[derive(Clone, Debug)]
pub struct CursorShapeData {
    pub kind: u8,
    pub width: u16,
    pub height: u16,
    pub hot_x: u16,
    pub hot_y: u16,
    pub data: Vec<u8>,
}

pub enum CapturedOutput {
    Timeout,
    CursorOnly {
        x: i32,
        y: i32,
        visible: bool,
        shape: Option<CursorShapeData>,
    },
    Frame {
        width: u16,
        height: u16,
        bgra: Vec<u8>,
        gpu_texture: Option<ID3D11Texture2D>,
        moves: Vec<MoveRectOp>,
        dirty: Vec<TileRect>,
        cursor_x: i32,
        cursor_y: i32,
        cursor_visible: bool,
        cursor_shape: Option<CursorShapeData>,
    },
}

pub struct DdaCapturer {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    output1: IDXGIOutput1,
    dupl: Option<IDXGIOutputDuplication>,
    staging: Option<ID3D11Texture2D>,
    pub width: u16,
    pub height: u16,
    meta_buf: Vec<u8>,
    pointer_buf: Vec<u8>,
    cpu_buf: Vec<u8>,
    first_frame_sent: bool,
}

impl DdaCapturer {
    pub fn for_monitor_rect(target_rect: RECT) -> Result<Self, String> {
        unsafe {
            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
            let mut ai = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(ai) {
                ai += 1;
                let mut oi = 0u32;
                while let Ok(output) = adapter.EnumOutputs(oi) {
                    oi += 1;
                    let desc = output.GetDesc().map_err(|e| format!("GetDesc: {e}"))?;
                    let r = desc.DesktopCoordinates;
                    if r == target_rect
                        || (r.left == target_rect.left && r.top == target_rect.top)
                    {
                        let output1: IDXGIOutput1 =
                            output.cast().map_err(|e| format!("IDXGIOutput1: {e}"))?;
                        let mut device = None;
                        let mut context = None;
                        D3D11CreateDevice(
                            &adapter,
                            D3D_DRIVER_TYPE_UNKNOWN,
                            HMODULE::default(),
                            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                            Some(&[D3D_FEATURE_LEVEL_11_0]),
                            D3D11_SDK_VERSION,
                            Some(&mut device),
                            None,
                            Some(&mut context),
                        )
                        .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
                        let device = device.ok_or("no d3d11 device")?;
                        let context = context.ok_or("no d3d11 context")?;
                        let w = (r.right - r.left).max(1) as u16;
                        let h = (r.bottom - r.top).max(1) as u16;
                        let mut cap = Self {
                            device,
                            context,
                            output1,
                            dupl: None,
                            staging: None,
                            width: w,
                            height: h,
                            meta_buf: vec![0u8; 8192],
                            pointer_buf: vec![0u8; 16384],
                            cpu_buf: vec![0u8; usize::from(w) * usize::from(h) * 4],
                            first_frame_sent: false,
                        };
                        cap.recreate_duplication()?;
                        return Ok(cap);
                    }
                }
            }
            Err("matching DXGI output not found".into())
        }
    }

    fn recreate_duplication(&mut self) -> Result<(), String> {
        self.dupl = None;
        self.first_frame_sent = false;
        unsafe {
            let dupl = self
                .output1
                .DuplicateOutput(&self.device)
                .map_err(|e| format!("DuplicateOutput: {e}"))?;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: u32::from(self.width),
                Height: u32::from(self.height),
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            self.device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .map_err(|e| format!("CreateTexture2D staging: {e}"))?;
            self.staging = staging;
            self.dupl = Some(dupl);
        }
        Ok(())
    }

    pub fn capture_next(
        &mut self,
        timeout_ms: u32,
        need_cpu_readback: bool,
    ) -> Result<CapturedOutput, String> {
        if self.dupl.is_none() {
            self.recreate_duplication()?;
        }
        let dupl = self.dupl.as_ref().unwrap().clone();
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;

        let hr = unsafe { dupl.AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource) };
        if let Err(err) = hr {
            if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(CapturedOutput::Timeout);
            }
            if err.code() == DXGI_ERROR_ACCESS_LOST {
                let _ = self.recreate_duplication();
                return Ok(CapturedOutput::Timeout);
            }
            return Err(format!("AcquireNextFrame: {err}"));
        }

        // Guard ensuring ReleaseFrame always runs before returning!
        struct ReleaseGuard<'a>(&'a IDXGIOutputDuplication);
        impl Drop for ReleaseGuard<'_> {
            fn drop(&mut self) {
                unsafe {
                    let _ = self.0.ReleaseFrame();
                }
            }
        }
        let _guard = ReleaseGuard(&dupl);

        let mut cursor_shape = None;
        if frame_info.PointerShapeBufferSize > 0 {
            let need = frame_info.PointerShapeBufferSize as usize;
            if self.pointer_buf.len() < need {
                self.pointer_buf.resize(need, 0);
            }
            let mut required = 0u32;
            let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
            if unsafe {
                dupl.GetFramePointerShape(
                    self.pointer_buf.len() as u32,
                    self.pointer_buf.as_mut_ptr().cast(),
                    &mut required,
                    &mut shape_info,
                )
            }
            .is_ok()
            {
                cursor_shape = Some(CursorShapeData {
                    kind: shape_info.Type as u8,
                    width: shape_info.Width as u16,
                    height: shape_info.Height as u16,
                    hot_x: shape_info.HotSpot.x as u16,
                    hot_y: shape_info.HotSpot.y as u16,
                    data: self.pointer_buf[..required as usize].to_vec(),
                });
            }
        }

        let cx = frame_info.PointerPosition.Position.x;
        let cy = frame_info.PointerPosition.Position.y;
        let cvis = frame_info.PointerPosition.Visible.as_bool();

        // Filter out pointer-only ticks only after the first full frame of a new duplication has been delivered.
        if self.first_frame_sent
            && frame_info.LastPresentTime == 0
            && frame_info.TotalMetadataBufferSize == 0
        {
            return Ok(CapturedOutput::CursorOnly {
                x: cx,
                y: cy,
                visible: cvis,
                shape: cursor_shape,
            });
        }

        let mut moves = Vec::new();
        let mut dirty = Vec::new();
        let meta_size = frame_info.TotalMetadataBufferSize as usize;
        if meta_size > 0 {
            if self.meta_buf.len() < meta_size {
                self.meta_buf.resize(meta_size, 0);
            }
            let mut move_bytes = 0u32;
            if unsafe {
                dupl.GetFrameMoveRects(
                    self.meta_buf.len() as u32,
                    self.meta_buf.as_mut_ptr().cast::<DXGI_OUTDUPL_MOVE_RECT>(),
                    &mut move_bytes,
                )
            }
            .is_ok()
            {
                let cnt = (move_bytes as usize) / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
                let slice = unsafe {
                    std::slice::from_raw_parts(
                        self.meta_buf.as_ptr().cast::<DXGI_OUTDUPL_MOVE_RECT>(),
                        cnt,
                    )
                };
                for m in slice {
                    let w = (m.DestinationRect.right - m.DestinationRect.left).max(0) as u16;
                    let h = (m.DestinationRect.bottom - m.DestinationRect.top).max(0) as u16;
                    if w > 0 && h > 0 {
                        moves.push(MoveRectOp {
                            src_x: m.SourcePoint.x as i16,
                            src_y: m.SourcePoint.y as i16,
                            dst_x: m.DestinationRect.left as i16,
                            dst_y: m.DestinationRect.top as i16,
                            w,
                            h,
                        });
                    }
                }
            }

            let mut dirty_bytes = 0u32;
            if unsafe {
                dupl.GetFrameDirtyRects(
                    self.meta_buf.len() as u32,
                    self.meta_buf.as_mut_ptr().cast::<RECT>(),
                    &mut dirty_bytes,
                )
            }
            .is_ok()
            {
                let cnt = (dirty_bytes as usize) / std::mem::size_of::<RECT>();
                let slice =
                    unsafe { std::slice::from_raw_parts(self.meta_buf.as_ptr().cast::<RECT>(), cnt) };
                for r in slice {
                    let x = r.left.max(0) as u16;
                    let y = r.top.max(0) as u16;
                    let w = (r.right - r.left).max(0) as u16;
                    let h = (r.bottom - r.top).max(0) as u16;
                    if w > 0 && h > 0 {
                        dirty.push(TileRect { x, y, w, h });
                    }
                }
            }
        }

        if dirty.is_empty() && moves.is_empty() {
            dirty.push(TileRect {
                x: 0,
                y: 0,
                w: self.width,
                h: self.height,
            });
        }

        let res = resource.ok_or("missing desktop resource")?;
        let gpu_tex: ID3D11Texture2D = res.cast().map_err(|e| format!("cast tex2d: {e}"))?;

        if need_cpu_readback {
            let staging = self.staging.as_ref().ok_or("missing staging texture")?;
            unsafe {
                self.context.CopyResource(staging, &gpu_tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(|e| format!("Map staging: {e}"))?;
                let w = usize::from(self.width);
                let h = usize::from(self.height);
                let dst_stride = w * 4;
                self.cpu_buf.resize(h * dst_stride, 0);
                let src_base = mapped.pData.cast::<u8>();
                let src_pitch = mapped.RowPitch as usize;
                for row in 0..h {
                    let src_row = std::slice::from_raw_parts(src_base.add(row * src_pitch), dst_stride);
                    self.cpu_buf[row * dst_stride..(row + 1) * dst_stride].copy_from_slice(src_row);
                }
                self.context.Unmap(staging, 0);
            }
        }

        self.first_frame_sent = true;

        Ok(CapturedOutput::Frame {
            width: self.width,
            height: self.height,
            bgra: if need_cpu_readback {
                self.cpu_buf.clone()
            } else {
                Vec::new()
            },
            gpu_texture: Some(gpu_tex),
            moves,
            dirty,
            cursor_x: cx,
            cursor_y: cy,
            cursor_visible: cvis,
            cursor_shape,
        })
    }

    pub fn last_frame_bgra(&self) -> Option<&[u8]> {
        if self.first_frame_sent && !self.cpu_buf.is_empty() {
            Some(&self.cpu_buf)
        } else {
            None
        }
    }
}

/// Zero-driver fallback capturer for a single HWND via PrintWindow(PW_RENDERFULLCONTENT).
pub struct WindowFallbackCapturer {
    hwnd: HWND,
    mem_dc: HDC,
    bmp: HBITMAP,
    bits: *mut u8,
    width: u16,
    height: u16,
}

unsafe impl Send for WindowFallbackCapturer {}

impl WindowFallbackCapturer {
    pub fn new(hwnd_raw: isize) -> Result<Self, String> {
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let r = get_window_bounds(hwnd).ok_or("cannot get window bounds")?;
        let w = (r.right - r.left).clamp(64, 3840) as u16;
        let h = (r.bottom - r.top).clamp(64, 2160) as u16;
        unsafe {
            let mem_dc = CreateCompatibleDC(None);
            if mem_dc.is_invalid() {
                return Err("CreateCompatibleDC failed".into());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: i32::from(w),
                    biHeight: -i32::from(h), // top-down BGRA
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| format!("CreateDIBSection: {e}"))?;
            SelectObject(mem_dc, bmp.into());
            Ok(Self {
                hwnd,
                mem_dc,
                bmp,
                bits: bits.cast::<u8>(),
                width: w,
                height: h,
            })
        }
    }

    pub fn capture(&mut self) -> Result<(u16, u16, Vec<u8>), String> {
        if let Some(r) = get_window_bounds(self.hwnd) {
            let w = (r.right - r.left).clamp(64, 3840) as u16;
            let h = (r.bottom - r.top).clamp(64, 2160) as u16;
            if w != self.width || h != self.height {
                *self = Self::new(self.hwnd.0 as isize)?;
            }
        }
        unsafe {
            if !PrintWindow(self.hwnd, self.mem_dc, PRINT_WINDOW_FLAGS(2)).as_bool() {
                return Err("PrintWindow failed (window closed or protected)".into());
            }
            let len = usize::from(self.width) * usize::from(self.height) * 4;
            let slice = std::slice::from_raw_parts(self.bits, len);
            Ok((self.width, self.height, slice.to_vec()))
        }
    }
}

impl Drop for WindowFallbackCapturer {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.mem_dc);
        }
    }
}
