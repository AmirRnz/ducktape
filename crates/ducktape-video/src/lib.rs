pub mod amf;
pub mod capture;
pub mod display;
pub mod ducktile;
pub mod mf_h264;
pub mod renderer;
pub mod watcher;
pub mod window_capture;

use amf::AmfH264Encoder;
use ducktape_protocol::{VIDEO_FLAG_HAS_CURSOR, VIDEO_FLAG_KEYFRAME, VIDEO_FLAG_REFINEMENT, VideoCodec};
use ducktile::{DuckTileEncoder, MoveRectOp, TileRect};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CodecPreference {
    AutoHybrid,
    DuckTileOnly,
    H264Prefer,
}

pub struct EncodedFrame {
    pub codec: VideoCodec,
    pub flags: u8,
    pub tile_gen: u32,
    pub payload: Vec<u8>,
}

/// Adaptive Hybrid Video Encoder:
/// - Routes static & <=25% UI dirty rects through DuckTile lossless (4:4:4 ClearType text)
/// - Promotes sustained >25% motion to AMD AMF H.264 (if client supports HW H.264) or DuckTile MotionLite
/// - Emits a crisp 4:4:4 lossless DuckTile refinement pass ~150ms after motion stops.
pub struct HybridVideoEncoder {
    tile_enc: DuckTileEncoder,
    amf_enc: Option<AmfH264Encoder>,
    pref: CodecPreference,
    client_h264_hw: bool,
    high_motion_streak: u32,
    was_in_motion: bool,
    last_motion_at: Instant,
    refinement_pending: bool,
    tile_gen: u32,
    width: u16,
    height: u16,
}

impl HybridVideoEncoder {
    pub fn new(
        device: Option<(&ID3D11Device, &ID3D11DeviceContext)>,
        width: u16,
        height: u16,
        pref: CodecPreference,
        client_h264_hw: bool,
        bitrate_bps: i64,
    ) -> Self {
        let amf_enc = if pref != CodecPreference::DuckTileOnly
            && client_h264_hw
            && let Some((dev, ctx)) = device
        {
            AmfH264Encoder::new(dev, ctx, width, height, bitrate_bps, 60).ok()
        } else {
            None
        };
        Self {
            tile_enc: DuckTileEncoder::new(width, height),
            amf_enc,
            pref,
            client_h264_hw,
            high_motion_streak: 0,
            was_in_motion: false,
            last_motion_at: Instant::now(),
            refinement_pending: false,
            tile_gen: 1,
            width,
            height,
        }
    }

    pub fn has_amf(&self) -> bool {
        self.amf_enc.is_some()
    }

    pub fn invalidate_keyframe(&mut self) {
        self.tile_enc.invalidate();
    }

    pub fn encode(
        &mut self,
        bgra: &[u8],
        gpu_tex: Option<&ID3D11Texture2D>,
        moves: &[MoveRectOp],
        dirty: &[TileRect],
        force_keyframe: bool,
        cursor_attached: bool,
    ) -> Option<EncodedFrame> {
        let full_px = usize::from(self.width) * usize::from(self.height);
        let dirty_px: usize = dirty
            .iter()
            .map(|r| usize::from(r.w) * usize::from(r.h))
            .sum();
        let heavy_change = full_px > 0 && dirty_px * 4 > full_px; // >25% of screen area

        if heavy_change {
            self.high_motion_streak = self.high_motion_streak.saturating_add(1);
            self.last_motion_at = Instant::now();
        } else {
            self.high_motion_streak = 0;
        }

        let use_h264 = self.pref == CodecPreference::H264Prefer
            || (self.pref == CodecPreference::AutoHybrid
                && self.client_h264_hw
                && self.amf_enc.is_some()
                && self.high_motion_streak >= 3);

        let cursor_flag = if cursor_attached {
            VIDEO_FLAG_HAS_CURSOR
        } else {
            0
        };

        if use_h264
            && let Some(amf) = self.amf_enc.as_mut()
            && let Some(tex) = gpu_tex
            && let Ok(Some(h264)) = amf.encode_d3d11_texture(tex, force_keyframe)
            && !h264.is_empty()
        {
            self.was_in_motion = true;
            self.refinement_pending = true;
            self.tile_gen = self.tile_gen.wrapping_add(1);
            let mut flags = cursor_flag;
            if force_keyframe || mf_h264::has_idr_nalu(&h264) {
                flags |= VIDEO_FLAG_KEYFRAME;
            }
            return Some(EncodedFrame {
                codec: VideoCodec::H264AnnexB,
                flags,
                tile_gen: self.tile_gen,
                payload: h264,
            });
        }

        // Fallback to MotionLite if heavy sustained motion without HW H.264
        let motion_lite = self.pref == CodecPreference::AutoHybrid
            && self.high_motion_streak >= 4
            && self.amf_enc.is_none();

        if motion_lite {
            self.was_in_motion = true;
            self.refinement_pending = true;
        } else if self.was_in_motion
            && !heavy_change
            && self.refinement_pending
            && self.last_motion_at.elapsed() >= Duration::from_millis(150)
        {
            self.was_in_motion = false;
            self.refinement_pending = false;
            self.tile_gen = self.tile_gen.wrapping_add(1);
            let (codec, payload) = self.tile_enc.encode_frame(
                bgra,
                usize::from(self.width) * 4,
                &[],
                &[TileRect {
                    x: 0,
                    y: 0,
                    w: self.width,
                    h: self.height,
                }],
                true,
                false,
            );
            return Some(EncodedFrame {
                codec,
                flags: VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_REFINEMENT | cursor_flag,
                tile_gen: self.tile_gen,
                payload,
            });
        }

        self.tile_gen = self.tile_gen.wrapping_add(1);
        let (mut codec, mut payload) = self.tile_enc.encode_frame(
            bgra,
            usize::from(self.width) * 4,
            moves,
            dirty,
            force_keyframe,
            motion_lite,
        );
        // Keep AutoHybrid keyframes compact (<= 200 RS-FEC shards) so Wi-Fi wakes reliably,
        // then follow up with a 4:4:4 lossless refinement pass once motion settles.
        if force_keyframe
            && !motion_lite
            && self.pref == CodecPreference::AutoHybrid
            && payload.len() > 200 * 1126
        {
            self.tile_enc.invalidate();
            let (mc, mp) = self.tile_enc.encode_frame(
                bgra,
                usize::from(self.width) * 4,
                &[],
                dirty,
                true,
                true,
            );
            if !mp.is_empty() && mp.len() < payload.len() {
                codec = mc;
                payload = mp;
                self.was_in_motion = true;
                self.refinement_pending = true;
                self.last_motion_at = Instant::now();
            }
        }
        if payload.is_empty() {
            return None;
        }
        let flags = cursor_flag | if force_keyframe { VIDEO_FLAG_KEYFRAME } else { 0 };
        Some(EncodedFrame {
            codec,
            flags,
            tile_gen: self.tile_gen,
            payload,
        })
    }
}
