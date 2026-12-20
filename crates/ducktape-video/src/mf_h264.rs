use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL,
    D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_FORMAT_SUPPORT_DECODER_OUTPUT, D3D11_FORMAT_SUPPORT_SHADER_SAMPLE,
    D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, CODECAPI_AVLowLatencyMode, IMFActivate, IMFSample, IMFTransform,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_VERSION, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFStartup, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_HARDWARE, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
    MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::core::GUID;

#[derive(Clone, Debug)]
pub struct GpuCapabilities {
    pub adapter_name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub feature_level: u32,
    pub nv12_decoder_output: bool,
    pub nv12_shader_srv: bool,
    pub h264_hw_decode_safe: bool,
    pub h264_hw_encode_mft: bool,
    pub flip_discard_safe: bool,
}

fn utf16_z(s: &[u16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

/// Probe startup Direct3D11 / DXGI / Media Foundation hardware capabilities.
/// Safely identifies legacy WDDM 1.2/1.3 GPUs (e.g. Intel HD 3000/4000) so DuckTape
/// avoids `FLIP_DISCARD` black screens and `NV12` SRV crashes on old Windows 10 laptops.
pub fn probe_gpu_capabilities() -> GpuCapabilities {
    let mut caps = GpuCapabilities {
        adapter_name: "Software / Basic Display".into(),
        vendor_id: 0,
        device_id: 0,
        feature_level: 0,
        nv12_decoder_output: false,
        nv12_shader_srv: false,
        h264_hw_decode_safe: false,
        h264_hw_encode_mft: false,
        flip_discard_safe: false,
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, 0);

        if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>()
            && let Ok(adapter) = factory.EnumAdapters1(0)
            && let Ok(desc) = adapter.GetDesc1()
        {
            caps.adapter_name = utf16_z(&desc.Description);
            caps.vendor_id = desc.VendorId;
            caps.device_id = desc.DeviceId;

            let levels = [
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            let mut dev: Option<ID3D11Device> = None;
            let mut fl = D3D_FEATURE_LEVEL::default();
            let hr = D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                Some(&mut fl),
                None,
            );
            if hr.is_err() {
                let _ = D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    Some(&mut fl),
                    None,
                );
            }

            caps.feature_level = fl.0 as u32;
            if let Some(d) = dev
                && let Ok(fmt) = d.CheckFormatSupport(DXGI_FORMAT_NV12)
            {
                caps.nv12_decoder_output =
                    (fmt & D3D11_FORMAT_SUPPORT_DECODER_OUTPUT.0 as u32) != 0;
                caps.nv12_shader_srv = (fmt & D3D11_FORMAT_SUPPORT_SHADER_SAMPLE.0 as u32) != 0;
            }

            let lower = caps.adapter_name.to_ascii_lowercase();
            let is_ms_basic = lower.contains("microsoft basic");
            let is_hd_3000 =
                lower.contains("hd graphics 3000") || lower.contains("hd graphics 2000");
            let is_hd_4000 =
                lower.contains("hd graphics 4000") || lower.contains("hd graphics 2500");

            caps.flip_discard_safe = !is_ms_basic
                && !is_hd_3000
                && !is_hd_4000
                && caps.feature_level >= D3D_FEATURE_LEVEL_11_1.0 as u32;
            caps.h264_hw_decode_safe = !is_ms_basic
                && !is_hd_3000
                && caps.nv12_decoder_output
                && caps.feature_level >= D3D_FEATURE_LEVEL_11_0.0 as u32;
        }

        let in_type = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let out_type = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        if MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE,
            Some(&in_type),
            Some(&out_type),
            &mut activates,
            &mut count,
        )
        .is_ok()
            && count > 0
            && !activates.is_null()
        {
            caps.h264_hw_encode_mft = true;
            for i in 0..count as usize {
                std::ptr::drop_in_place(activates.add(i));
            }
            CoTaskMemFree(Some(activates.cast()));
        }
    }

    caps
}

pub fn has_idr_nalu(annex_b: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 4 < annex_b.len() {
        if annex_b[i] == 0 && annex_b[i + 1] == 0 {
            let (sc_len, nalu_off) = if annex_b[i + 2] == 1 {
                (3, i + 3)
            } else if i + 4 < annex_b.len() && annex_b[i + 2] == 0 && annex_b[i + 3] == 1 {
                (4, i + 4)
            } else {
                i += 1;
                continue;
            };
            if nalu_off < annex_b.len() && (annex_b[nalu_off] & 0x1F) == 5 {
                return true;
            }
            i += sc_len;
        } else {
            i += 1;
        }
    }
    false
}

pub fn verify_mf_low_latency_guid() -> (GUID, GUID) {
    (CLSID_MSH264DecoderMFT, CODECAPI_AVLowLatencyMode)
}

pub struct MfH264Decoder {
    transform: IMFTransform,
    width: u16,
    height: u16,
    pts: i64,
}

unsafe impl Send for MfH264Decoder {}

impl MfH264Decoder {
    pub fn new(width: u16, height: u16) -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = MFStartup(MF_VERSION, 0);

            let transform: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("CoCreateInstance MSH264DecoderMFT: {e}"))?;

            if let Ok(attrs) = transform.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }

            let in_type = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType: {e}"))?;
            in_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("SetGUID major: {e}"))?;
            in_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                .map_err(|e| format!("SetGUID h264: {e}"))?;
            let packed_size = (u64::from(width) << 32) | u64::from(height);
            let _ = in_type.SetUINT64(&MF_MT_FRAME_SIZE, packed_size);
            transform
                .SetInputType(0, &in_type, 0)
                .map_err(|e| format!("SetInputType: {e}"))?;

            let mut dec = Self {
                transform,
                width,
                height,
                pts: 0,
            };
            dec.select_nv12_output()?;
            let _ = dec
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = dec
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            Ok(dec)
        }
    }

    unsafe fn select_nv12_output(&mut self) -> Result<(), String> {
        unsafe {
            let mut idx = 0u32;
            while let Ok(out_type) = self.transform.GetOutputAvailableType(0, idx) {
                idx += 1;
                if let Ok(sub) = out_type.GetGUID(&MF_MT_SUBTYPE)
                    && sub == MFVideoFormat_NV12
                {
                    if let Ok(sz) = out_type.GetUINT64(&MF_MT_FRAME_SIZE) {
                        let w = (sz >> 32) as u16;
                        let h = (sz & 0xFFFF) as u16;
                        if w > 0 && h > 0 {
                            self.width = w;
                            self.height = h;
                        }
                    }
                    self.transform
                        .SetOutputType(0, &out_type, 0)
                        .map_err(|e| format!("SetOutputType NV12: {e}"))?;
                    return Ok(());
                }
            }
        }
        Err("NV12 output type not offered by H264 decoder".into())
    }

    pub fn decode_annex_b(
        &mut self,
        annex_b: &[u8],
        out_bgra: &mut Vec<u8>,
    ) -> Result<Option<(u16, u16)>, String> {
        if annex_b.is_empty() {
            return Ok(None);
        }
        unsafe {
            let buf = MFCreateMemoryBuffer(annex_b.len() as u32)
                .map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None)
                .map_err(|e| format!("buf Lock: {e}"))?;
            std::ptr::copy_nonoverlapping(annex_b.as_ptr(), ptr, annex_b.len());
            let _ = buf.Unlock();
            let _ = buf.SetCurrentLength(annex_b.len() as u32);

            let sample = MFCreateSample().map_err(|e| format!("MFCreateSample: {e}"))?;
            sample
                .AddBuffer(&buf)
                .map_err(|e| format!("AddBuffer: {e}"))?;
            let _ = sample.SetSampleTime(self.pts);
            let _ = sample.SetSampleDuration(166_667);
            self.pts += 166_667;

            self.transform
                .ProcessInput(0, &sample, 0)
                .map_err(|e| format!("ProcessInput: {e}"))?;

            for _ in 0..4 {
                let info = self
                    .transform
                    .GetOutputStreamInfo(0)
                    .map_err(|e| format!("GetOutputStreamInfo: {e}"))?;
                let provides = (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                let allocated_sample: Option<IMFSample> = if !provides {
                    let s = MFCreateSample().map_err(|e| format!("MFCreateSample out: {e}"))?;
                    let b = MFCreateMemoryBuffer(info.cbSize.max(4096))
                        .map_err(|e| format!("MFCreateMemoryBuffer out: {e}"))?;
                    let _ = s.AddBuffer(&b);
                    Some(s)
                } else {
                    None
                };

                let mut odb = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(allocated_sample),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let res = self.transform.ProcessOutput(0, &mut odb, &mut status);
                let out_sample = std::mem::ManuallyDrop::into_inner(std::ptr::read(&odb[0].pSample));
                let _ = std::mem::ManuallyDrop::into_inner(std::ptr::read(&odb[0].pEvents));

                match res {
                    Ok(()) => {
                        if let Some(s) = out_sample {
                            let buf_out = s
                                .ConvertToContiguousBuffer()
                                .map_err(|e| format!("ConvertToContiguousBuffer: {e}"))?;
                            let mut p: *mut u8 = std::ptr::null_mut();
                            let mut cur_len = 0u32;
                            buf_out
                                .Lock(&mut p, None, Some(&mut cur_len))
                                .map_err(|e| format!("out Lock: {e}"))?;
                            let nv12 = std::slice::from_raw_parts(p, cur_len as usize);
                            nv12_to_bgra(
                                nv12,
                                usize::from(self.width),
                                usize::from(self.height),
                                out_bgra,
                            );
                            let _ = buf_out.Unlock();
                            return Ok(Some((self.width, self.height)));
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        self.select_nv12_output()?;
                        continue;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        return Ok(None);
                    }
                    Err(e) => return Err(format!("ProcessOutput: {e}")),
                }
            }
            Ok(None)
        }
    }
}

fn nv12_to_bgra(nv12: &[u8], w: usize, h: usize, out_bgra: &mut Vec<u8>) {
    // Handle coded height >= h (e.g. 1088 macroblock padding for 1080p)
    let coded_h = if nv12.len() >= w * ((h + 15) & !15) * 3 / 2 {
        (h + 15) & !15
    } else {
        h
    };
    let y_size = w * coded_h;
    if nv12.len() < y_size + (w * (coded_h / 2)) {
        return;
    }
    let y_plane = &nv12[..y_size];
    let uv_plane = &nv12[y_size..];

    out_bgra.resize(w * h * 4, 255);
    for row in 0..h {
        let uv_row = (row / 2) * w;
        let y_row = row * w;
        let dst_row = &mut out_bgra[row * w * 4..(row + 1) * w * 4];
        for col in 0..w {
            let y = (i32::from(y_plane[y_row + col]) - 16).max(0);
            let uv_idx = uv_row + (col & !1);
            let u = i32::from(uv_plane[uv_idx]) - 128;
            let v = i32::from(uv_plane[uv_idx + 1]) - 128;
            let c = 298 * y;
            let r = ((c + 409 * v + 128) >> 8).clamp(0, 255) as u8;
            let g = ((c - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
            let b = ((c + 516 * u + 128) >> 8).clamp(0, 255) as u8;
            let off = col * 4;
            dst_row[off] = b;
            dst_row[off + 1] = g;
            dst_row[off + 2] = r;
            dst_row[off + 3] = 255;
        }
    }
}
