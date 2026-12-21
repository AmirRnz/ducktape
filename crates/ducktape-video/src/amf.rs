use std::ffi::c_void;
use std::ptr::null_mut;
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{Interface, PCSTR, PCWSTR};

const AMF_OK: i32 = 0;
const AMF_REPEAT: i32 = 24;
const AMF_INPUT_FULL: i32 = 25;

const AMF_DX11_0: i32 = 110;
const AMF_MEMORY_DX11: i32 = 3;
const AMF_SURFACE_NV12: i32 = 1;
const AMF_SURFACE_BGRA: i32 = 3;

const AMF_VARIANT_BOOL: u32 = 1;
const AMF_VARIANT_INT64: u32 = 2;
const AMF_VARIANT_SIZE: u32 = 5;
const AMF_VARIANT_RATE: u32 = 7;

#[repr(C)]
#[derive(Clone, Copy)]
struct AMFGuid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const IID_AMF_BUFFER: AMFGuid = AMFGuid {
    data1: 0xb04b7248,
    data2: 0xb6f0,
    data3: 0x4321,
    data4: [0xb6, 0x91, 0xba, 0xa4, 0x74, 0x0f, 0x9f, 0xcb],
};

#[repr(C)]
#[derive(Clone, Copy)]
struct AMFSize {
    width: i32,
    height: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AMFRate {
    num: u32,
    den: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union AMFVariantPayload {
    bool_val: u8,
    int64_val: i64,
    size_val: AMFSize,
    rate_val: AMFRate,
    raw_16: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AMFVariantStruct {
    r#type: u32,
    _pad: u32,
    payload: AMFVariantPayload,
}

impl AMFVariantStruct {
    fn from_bool(v: bool) -> Self {
        let mut s = Self {
            r#type: AMF_VARIANT_BOOL,
            _pad: 0,
            payload: AMFVariantPayload { raw_16: [0, 0] },
        };
        s.payload.bool_val = u8::from(v);
        s
    }

    fn from_i64(v: i64) -> Self {
        Self {
            r#type: AMF_VARIANT_INT64,
            _pad: 0,
            payload: AMFVariantPayload { int64_val: v },
        }
    }

    fn from_size(w: i32, h: i32) -> Self {
        Self {
            r#type: AMF_VARIANT_SIZE,
            _pad: 0,
            payload: AMFVariantPayload {
                size_val: AMFSize {
                    width: w,
                    height: h,
                },
            },
        }
    }

    fn from_rate(num: u32, den: u32) -> Self {
        Self {
            r#type: AMF_VARIANT_RATE,
            _pad: 0,
            payload: AMFVariantPayload {
                rate_val: AMFRate { num, den },
            },
        }
    }
}

#[repr(C)]
struct AMFFactory {
    vtbl: *const AMFFactoryVtbl,
}

#[repr(C)]
struct AMFFactoryVtbl {
    create_context: unsafe extern "system" fn(*mut AMFFactory, *mut *mut AMFContext) -> i32,
    create_component: unsafe extern "system" fn(
        *mut AMFFactory,
        *mut AMFContext,
        *const u16,
        *mut *mut AMFComponent,
    ) -> i32,
}

#[repr(C)]
struct AMFContext {
    vtbl: *const AMFContextVtbl,
}

#[repr(C)]
struct AMFContextVtbl {
    // 0..2 AMFInterface
    acquire: unsafe extern "system" fn(*mut AMFContext) -> isize,
    release: unsafe extern "system" fn(*mut AMFContext) -> isize,
    query_interface:
        unsafe extern "system" fn(*mut AMFContext, *const AMFGuid, *mut *mut c_void) -> i32,
    // 3..12 AMFPropertyStorage
    _prop: [*const c_void; 10],
    // 13 Terminate
    terminate: unsafe extern "system" fn(*mut AMFContext) -> i32,
    // 14..17 DX9
    _dx9: [*const c_void; 4],
    // 18 InitDX11
    init_dx11: unsafe extern "system" fn(*mut AMFContext, *mut c_void, i32) -> i32,
    // 19..21 GetDX11Device, LockDX11, UnlockDX11
    _dx11_rest: [*const c_void; 3],
    // 22..29 OpenCL (8), 30..34 OpenGL (5), 35..38 XV (4), 39..42 Gralloc (4), 43..45 Alloc (3)
    _mid: [*const c_void; 24],
    // 46..48 CreateBufferFromHostNative, CreateSurfaceFromHostNative, CreateSurfaceFromDX9Native
    _wrap_pre: [*const c_void; 3],
    // 49 CreateSurfaceFromDX11Native
    create_surface_from_dx11: unsafe extern "system" fn(
        *mut AMFContext,
        *mut c_void,
        *mut *mut AMFData,
        *mut c_void,
    ) -> i32,
}

#[repr(C)]
struct AMFComponent {
    vtbl: *const AMFComponentVtbl,
}

#[repr(C)]
struct AMFComponentVtbl {
    // 0..2
    acquire: unsafe extern "system" fn(*mut AMFComponent) -> isize,
    release: unsafe extern "system" fn(*mut AMFComponent) -> isize,
    query_interface:
        unsafe extern "system" fn(*mut AMFComponent, *const AMFGuid, *mut *mut c_void) -> i32,
    // 3..12 AMFPropertyStorage
    set_property:
        unsafe extern "system" fn(*mut AMFComponent, *const u16, AMFVariantStruct) -> i32,
    _prop_rest: [*const c_void; 9],
    // 13..16 AMFPropertyStorageEx
    _prop_ex: [*const c_void; 4],
    // 17..23
    init: unsafe extern "system" fn(*mut AMFComponent, i32, i32, i32) -> i32,
    reinit: unsafe extern "system" fn(*mut AMFComponent, i32, i32) -> i32,
    terminate: unsafe extern "system" fn(*mut AMFComponent) -> i32,
    drain: unsafe extern "system" fn(*mut AMFComponent) -> i32,
    flush: unsafe extern "system" fn(*mut AMFComponent) -> i32,
    submit_input: unsafe extern "system" fn(*mut AMFComponent, *mut AMFData) -> i32,
    query_output: unsafe extern "system" fn(*mut AMFComponent, *mut *mut AMFData) -> i32,
}

#[repr(C)]
struct AMFData {
    vtbl: *const AMFDataVtbl,
}

#[repr(C)]
struct AMFDataVtbl {
    acquire: unsafe extern "system" fn(*mut AMFData) -> isize,
    release: unsafe extern "system" fn(*mut AMFData) -> isize,
    query_interface:
        unsafe extern "system" fn(*mut AMFData, *const AMFGuid, *mut *mut c_void) -> i32,
    // 3..12 AMFPropertyStorage
    _prop: [*const c_void; 10],
    // 13..22 AMFData
    _data: [*const c_void; 10],
}

#[repr(C)]
struct AMFBuffer {
    vtbl: *const AMFBufferVtbl,
}

#[repr(C)]
struct AMFBufferVtbl {
    acquire: unsafe extern "system" fn(*mut AMFBuffer) -> isize,
    release: unsafe extern "system" fn(*mut AMFBuffer) -> isize,
    query_interface:
        unsafe extern "system" fn(*mut AMFBuffer, *const AMFGuid, *mut *mut c_void) -> i32,
    _prop: [*const c_void; 10],
    _data: [*const c_void; 10],
    set_size: unsafe extern "system" fn(*mut AMFBuffer, usize) -> i32,
    get_size: unsafe extern "system" fn(*mut AMFBuffer) -> usize,
    get_native: unsafe extern "system" fn(*mut AMFBuffer) -> *mut c_void,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

type AmfQueryVersionFn = unsafe extern "C" fn(*mut u64) -> i32;
type AmfInitFn = unsafe extern "C" fn(u64, *mut *mut AMFFactory) -> i32;

pub struct AmfH264Encoder {
    dll: HMODULE,
    context: *mut AMFContext,
    converter: *mut AMFComponent,
    encoder: *mut AMFComponent,
    copy_tex: ID3D11Texture2D,
    d3d_ctx: ID3D11DeviceContext,
    pub width: u16,
    pub height: u16,
    pub amf_version: u64,
}

unsafe impl Send for AmfH264Encoder {}

impl AmfH264Encoder {
    pub fn is_runtime_present() -> bool {
        let name = wide("amfrt64.dll");
        unsafe {
            if let Ok(h) = LoadLibraryW(PCWSTR(name.as_ptr())) {
                let _ = FreeLibrary(h);
                true
            } else {
                false
            }
        }
    }

    pub fn new(
        device: &ID3D11Device,
        d3d_ctx: &ID3D11DeviceContext,
        width: u16,
        height: u16,
        bitrate_bps: i64,
        fps: u32,
    ) -> Result<Self, String> {
        // Clamp to H.264 L4.1 safe max 1920x1080
        let w = i32::from(width.max(16));
        let h = i32::from(height.max(16));

        let dll_name = wide("amfrt64.dll");
        let dll = unsafe { LoadLibraryW(PCWSTR(dll_name.as_ptr())) }
            .map_err(|e| format!("LoadLibraryW(amfrt64.dll): {e}"))?;

        let init_result = (|| -> Result<Self, String> {
            let qv_sym = unsafe { GetProcAddress(dll, PCSTR(c"AMFQueryVersion".as_ptr().cast())) }
                .ok_or("missing AMFQueryVersion")?;
            let init_sym = unsafe { GetProcAddress(dll, PCSTR(c"AMFInit".as_ptr().cast())) }
                .ok_or("missing AMFInit")?;

            let query_version: AmfQueryVersionFn = unsafe { std::mem::transmute(qv_sym) };
            let amf_init: AmfInitFn = unsafe { std::mem::transmute(init_sym) };

            let mut runtime_ver: u64 = 0;
            let r = unsafe { query_version(&mut runtime_ver) };
            if r != AMF_OK {
                return Err(format!("AMFQueryVersion failed: {r}"));
            }
            let sdk_ver: u64 = (1u64 << 48) | (5u64 << 32) | (3u64 << 16);
            let req_ver = runtime_ver.min(sdk_ver);

            let mut factory: *mut AMFFactory = null_mut();
            let r = unsafe { amf_init(req_ver, &mut factory) };
            if r != AMF_OK || factory.is_null() {
                return Err(format!("AMFInit failed: {r}"));
            }

            let mut context: *mut AMFContext = null_mut();
            let r = unsafe { ((*(*factory).vtbl).create_context)(factory, &mut context) };
            if r != AMF_OK || context.is_null() {
                return Err(format!("AMF CreateContext failed: {r}"));
            }

            let r = unsafe {
                ((*(*context).vtbl).init_dx11)(context, device.as_raw(), AMF_DX11_0)
            };
            if r != AMF_OK {
                unsafe {
                    ((*(*context).vtbl).terminate)(context);
                    ((*(*context).vtbl).release)(context);
                }
                return Err(format!("AMF InitDX11 failed: {r}"));
            }

            let conv_id = wide("AMFVideoConverter");
            let mut converter: *mut AMFComponent = null_mut();
            let r = unsafe {
                ((*(*factory).vtbl).create_component)(
                    factory,
                    context,
                    conv_id.as_ptr(),
                    &mut converter,
                )
            };
            if r != AMF_OK || converter.is_null() {
                unsafe {
                    ((*(*context).vtbl).terminate)(context);
                    ((*(*context).vtbl).release)(context);
                }
                return Err(format!("AMFVideoConverter create failed: {r}"));
            }

            let enc_id = wide("AMFVideoEncoderVCE_AVC");
            let mut encoder: *mut AMFComponent = null_mut();
            let r = unsafe {
                ((*(*factory).vtbl).create_component)(
                    factory,
                    context,
                    enc_id.as_ptr(),
                    &mut encoder,
                )
            };
            if r != AMF_OK || encoder.is_null() {
                unsafe {
                    ((*(*converter).vtbl).release)(converter);
                    ((*(*context).vtbl).terminate)(context);
                    ((*(*context).vtbl).release)(context);
                }
                return Err(format!("AMFVideoEncoderVCE_AVC create failed: {r}"));
            }

            unsafe {
                // Configure VideoConverter BGRA -> NV12 on DX11 GPU
                let cv = (*converter).vtbl;
                ((*cv).set_property)(
                    converter,
                    wide("MemoryType").as_ptr(),
                    AMFVariantStruct::from_i64(i64::from(AMF_MEMORY_DX11)),
                );
                ((*cv).set_property)(
                    converter,
                    wide("OutputFormat").as_ptr(),
                    AMFVariantStruct::from_i64(i64::from(AMF_SURFACE_NV12)),
                );
                ((*cv).set_property)(
                    converter,
                    wide("OutputSize").as_ptr(),
                    AMFVariantStruct::from_size(w, h),
                );
                let rc = ((*cv).init)(converter, AMF_SURFACE_BGRA, w, h);
                if rc != AMF_OK {
                    ((*(*encoder).vtbl).release)(encoder);
                    ((*cv).release)(converter);
                    ((*(*context).vtbl).terminate)(context);
                    ((*(*context).vtbl).release)(context);
                    return Err(format!("AMFVideoConverter Init failed: {rc}"));
                }

                // Configure Ultra-Low-Latency H.264 VCE Encoder
                let ev = (*encoder).vtbl;
                let set_i = |name: &str, val: i64| {
                    let _ = ((*ev).set_property)(
                        encoder,
                        wide(name).as_ptr(),
                        AMFVariantStruct::from_i64(val),
                    );
                };
                let set_b = |name: &str, val: bool| {
                    let _ = ((*ev).set_property)(
                        encoder,
                        wide(name).as_ptr(),
                        AMFVariantStruct::from_bool(val),
                    );
                };
                // Usage MUST be set first (1 = AMF_VIDEO_ENCODER_USAGE_ULTRA_LOW_LATENCY)
                set_i("Usage", 1);
                set_i("QualityPreset", 1); // Speed
                set_i("Profile", 77); // Main
                set_i("ProfileLevel", 41); // L4.1
                set_b("LowLatencyInternal", true);
                set_b("EnablePreAnalysis", false);
                set_b("EnableVBAQ", true);
                set_i("BPicturesPattern", 0);
                set_i("RateControlMethod", 3); // LATENCY_CONSTRAINED_VBR
                set_i("MaxNumRefFrames", 1);
                set_i("TargetBitrate", bitrate_bps);
                set_i("PeakBitrate", bitrate_bps + (bitrate_bps / 3));
                set_i("IntraRefreshMBsNumberPerSlot", 16);
                set_i("HeaderInsertionSpacing", 60);
                set_i("QueryTimeout", 4);
                let _ = ((*ev).set_property)(
                    encoder,
                    wide("FrameSize").as_ptr(),
                    AMFVariantStruct::from_size(w, h),
                );
                let _ = ((*ev).set_property)(
                    encoder,
                    wide("FrameRate").as_ptr(),
                    AMFVariantStruct::from_rate(fps.max(15), 1),
                );

                let re = ((*ev).init)(encoder, AMF_SURFACE_NV12, w, h);
                if re != AMF_OK {
                    ((*ev).release)(encoder);
                    ((*cv).terminate)(converter);
                    ((*cv).release)(converter);
                    ((*(*context).vtbl).terminate)(context);
                    ((*(*context).vtbl).release)(context);
                    return Err(format!("AMFVideoEncoderVCE_AVC Init failed: {re}"));
                }
            }

            let desc = D3D11_TEXTURE2D_DESC {
                Width: w as u32,
                Height: h as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut copy_tex = None;
            unsafe {
                device
                    .CreateTexture2D(&desc, None, Some(&mut copy_tex))
                    .map_err(|e| format!("CreateTexture2D AMF copy tex: {e}"))?;
            }

            Ok(Self {
                dll,
                context,
                converter,
                encoder,
                copy_tex: copy_tex.ok_or("missing copy_tex")?,
                d3d_ctx: d3d_ctx.clone(),
                width,
                height,
                amf_version: runtime_ver,
            })
        })();

        if init_result.is_err() {
            unsafe {
                let _ = FreeLibrary(dll);
            }
        }
        init_result
    }

    pub fn encode_d3d11_texture(
        &mut self,
        src_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Option<Vec<u8>>, String> {
        unsafe {
            // Blit captured frame into AMF-owned shader/RT texture so DDA ReleaseFrame can proceed immediately
            self.d3d_ctx.CopyResource(&self.copy_tex, src_tex);

            let mut bgra_data: *mut AMFData = null_mut();
            let r = ((*(*self.context).vtbl).create_surface_from_dx11)(
                self.context,
                self.copy_tex.as_raw(),
                &mut bgra_data,
                null_mut(),
            );
            if r != AMF_OK || bgra_data.is_null() {
                return Err(format!("CreateSurfaceFromDX11Native failed: {r}"));
            }

            let cv = (*self.converter).vtbl;
            let rs = ((*cv).submit_input)(self.converter, bgra_data);
            ((*(*bgra_data).vtbl).release)(bgra_data);
            if rs != AMF_OK && rs != AMF_INPUT_FULL {
                return Err(format!("Converter SubmitInput failed: {rs}"));
            }

            let mut nv12_data: *mut AMFData = null_mut();
            for _ in 0..8 {
                let rq = ((*cv).query_output)(self.converter, &mut nv12_data);
                if rq == AMF_OK && !nv12_data.is_null() {
                    break;
                }
                if rq != AMF_REPEAT {
                    return Ok(None);
                }
                std::thread::yield_now();
            }
            if nv12_data.is_null() {
                return Ok(None);
            }

            if force_idr {
                let _ = ((*(*nv12_data).vtbl).acquire)(nv12_data);
                // Force IDR picture type on encoder input surface property
                // Note: AMFData shares PropertyStorage at slot 3
                let set_prop: unsafe extern "system" fn(
                    *mut AMFData,
                    *const u16,
                    AMFVariantStruct,
                ) -> i32 = std::mem::transmute(((*(*nv12_data).vtbl)._prop)[0]);
                let _ = set_prop(
                    nv12_data,
                    wide("ForcePictureType").as_ptr(),
                    AMFVariantStruct::from_i64(2),
                );
                let _ = ((*(*nv12_data).vtbl).release)(nv12_data);
            }

            let ev = (*self.encoder).vtbl;
            let r_sub = ((*ev).submit_input)(self.encoder, nv12_data);
            ((*(*nv12_data).vtbl).release)(nv12_data);
            if r_sub != AMF_OK && r_sub != AMF_INPUT_FULL {
                return Err(format!("Encoder SubmitInput failed: {r_sub}"));
            }

            let mut out_data: *mut AMFData = null_mut();
            for _ in 0..16 {
                let rq = ((*ev).query_output)(self.encoder, &mut out_data);
                if rq == AMF_OK && !out_data.is_null() {
                    break;
                }
                if rq != AMF_REPEAT {
                    return Ok(None);
                }
                std::thread::yield_now();
            }
            if out_data.is_null() {
                return Ok(None);
            }

            let mut buf_ptr: *mut c_void = null_mut();
            let r_qi = ((*(*out_data).vtbl).query_interface)(
                out_data,
                &IID_AMF_BUFFER,
                &mut buf_ptr,
            );
            ((*(*out_data).vtbl).release)(out_data);
            if r_qi != AMF_OK || buf_ptr.is_null() {
                return Err(format!("AMFBuffer QueryInterface failed: {r_qi}"));
            }

            let buf = buf_ptr.cast::<AMFBuffer>();
            let sz = ((*(*buf).vtbl).get_size)(buf);
            let native = ((*(*buf).vtbl).get_native)(buf).cast::<u8>();
            let bytes = if sz > 0 && !native.is_null() {
                std::slice::from_raw_parts(native, sz).to_vec()
            } else {
                Vec::new()
            };
            ((*(*buf).vtbl).release)(buf);
            Ok(Some(bytes))
        }
    }
}

impl Drop for AmfH264Encoder {
    fn drop(&mut self) {
        unsafe {
            if !self.encoder.is_null() {
                ((*(*self.encoder).vtbl).terminate)(self.encoder);
                ((*(*self.encoder).vtbl).release)(self.encoder);
            }
            if !self.converter.is_null() {
                ((*(*self.converter).vtbl).terminate)(self.converter);
                ((*(*self.converter).vtbl).release)(self.converter);
            }
            if !self.context.is_null() {
                ((*(*self.context).vtbl).terminate)(self.context);
                ((*(*self.context).vtbl).release)(self.context);
            }
            let _ = FreeLibrary(self.dll);
        }
    }
}
