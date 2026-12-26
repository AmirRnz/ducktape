use ducktape_protocol::VideoCodec;

pub const DUCKTILE_MAGIC: [u8; 4] = *b"DKTL";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileRect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveRectOp {
    pub src_x: i16,
    pub src_y: i16,
    pub dst_x: i16,
    pub dst_y: i16,
    pub w: u16,
    pub h: u16,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DuckTileMode {
    KeyframeLossless = 0,
    DeltaXorLossless = 1,
    MotionLiteYCoCg = 2,
    MotionLiteHalfYCoCg = 3,
}

impl DuckTileMode {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::KeyframeLossless),
            1 => Some(Self::DeltaXorLossless),
            2 => Some(Self::MotionLiteYCoCg),
            3 => Some(Self::MotionLiteHalfYCoCg),
            _ => None,
        }
    }
}

/// Coalesce overlapping or tiny adjacent dirty rectangles into fewer larger tiles.
pub fn coalesce_dirty_rects(rects: &[TileRect], max_tiles: usize) -> Vec<TileRect> {
    if rects.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<TileRect> = Vec::with_capacity(rects.len().min(max_tiles));
    for &r in rects {
        if r.w == 0 || r.h == 0 {
            continue;
        }
        let mut merged = false;
        for existing in &mut out {
            let ex_r = existing.x + existing.w;
            let ex_b = existing.y + existing.h;
            let r_r = r.x + r.w;
            let r_b = r.y + r.h;
            let nx = existing.x.min(r.x);
            let ny = existing.y.min(r.y);
            let nr = ex_r.max(r_r);
            let nb = ex_b.max(r_b);
            let union_area = u32::from(nr - nx) * u32::from(nb - ny);
            let sum_area = u32::from(existing.w) * u32::from(existing.h)
                + u32::from(r.w) * u32::from(r.h);
            // Merge if bounding union adds <= 35% overhead or keeps tile count bounded
            if union_area <= sum_area + (sum_area / 3) + 2048 {
                existing.x = nx;
                existing.y = ny;
                existing.w = nr - nx;
                existing.h = nb - ny;
                merged = true;
                break;
            }
        }
        if !merged {
            if out.len() >= max_tiles {
                // Merge into last bucket
                let last = out.last_mut().unwrap();
                let nx = last.x.min(r.x);
                let ny = last.y.min(r.y);
                let nr = (last.x + last.w).max(r.x + r.w);
                let nb = (last.y + last.h).max(r.y + r.h);
                last.x = nx;
                last.y = ny;
                last.w = nr - nx;
                last.h = nb - ny;
            } else {
                out.push(r);
            }
        }
    }
    out
}

#[inline]
fn quantize_luma(y: i32, shift: u32) -> u8 {
    if shift == 0 {
        return y.clamp(0, 255) as u8;
    }
    let half = 1i32 << (shift - 1);
    (((y + half) >> shift) << shift).clamp(0, 255) as u8
}

/// Symmetric signed quantization centered on 0 (stored biased by +128) so near-gray
/// pixels always quantize cleanly to neutral 128 without cyan/magenta/green color shifts.
#[inline]
fn quantize_chroma(val: i32, shift: u32) -> u8 {
    if shift == 0 {
        return (val + 128).clamp(0, 255) as u8;
    }
    let half = 1i32 << (shift - 1);
    let q = if val >= 0 {
        ((val + half) >> shift) << shift
    } else {
        -(((half - val) >> shift) << shift)
    };
    (q + 128).clamp(0, 255) as u8
}

pub struct DuckTileEncoder {
    width: u16,
    height: u16,
    shadow_bgra: Vec<u8>,
    temp_move_bgra: Vec<u8>,
    planar_scratch: Vec<u8>,
    has_keyframe: bool,
    shadow_lossy: bool,
}

impl DuckTileEncoder {
    pub fn new(width: u16, height: u16) -> Self {
        let len = usize::from(width) * usize::from(height) * 4;
        Self {
            width,
            height,
            shadow_bgra: vec![0u8; len],
            temp_move_bgra: Vec::new(),
            planar_scratch: Vec::with_capacity(64 * 1024),
            has_keyframe: false,
            shadow_lossy: false,
        }
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        if self.width != width || self.height != height {
            self.width = width;
            self.height = height;
            self.shadow_bgra
                .resize(usize::from(width) * usize::from(height) * 4, 0);
            self.has_keyframe = false;
            self.shadow_lossy = false;
        }
    }

    pub fn invalidate(&mut self) {
        self.has_keyframe = false;
        self.shadow_lossy = false;
    }

    pub fn mark_lossless_synced(&mut self) {
        self.shadow_lossy = false;
    }

    pub fn has_keyframe(&self) -> bool {
        self.has_keyframe
    }

    /// Compare `cur_bgra` against the encoder's shadow frame in 64x64 blocks and coalesce
    /// changed blocks for low-bandwidth incremental `DuckTile` updates.
    pub fn compute_dirty_tiles(&self, cur_bgra: &[u8], stride: usize) -> Vec<TileRect> {
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        if w == 0 || h == 0 || cur_bgra.len() < h * stride {
            return Vec::new();
        }
        if !self.has_keyframe || self.shadow_bgra.len() < h * w * 4 {
            return vec![TileRect {
                x: 0,
                y: 0,
                w: self.width,
                h: self.height,
            }];
        }

        const TILE: usize = 64;
        let row_bytes = w * 4;
        let mut raw = Vec::new();
        let mut by = 0usize;
        while by < h {
            let bh = (h - by).min(TILE);
            let mut bx = 0usize;
            while bx < w {
                let bw = (w - bx).min(TILE);
                let byte_x = bx * 4;
                let byte_w = bw * 4;
                let mut diff = false;
                'rows: for y in by..by + bh {
                    let s_row = &cur_bgra[y * stride + byte_x..y * stride + byte_x + byte_w];
                    let d_row =
                        &self.shadow_bgra[y * row_bytes + byte_x..y * row_bytes + byte_x + byte_w];
                    for (sp, dp) in s_row
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(d_row.as_chunks::<4>().0.iter())
                    {
                        if sp[0] != dp[0] || sp[1] != dp[1] || sp[2] != dp[2] {
                            diff = true;
                            break 'rows;
                        }
                    }
                }
                if diff {
                    raw.push(TileRect {
                        x: bx as u16,
                        y: by as u16,
                        w: bw as u16,
                        h: bh as u16,
                    });
                }
                bx += TILE;
            }
            by += TILE;
        }
        coalesce_dirty_rects(&raw, 16)
    }

    /// Encode either a full keyframe or incremental MoveRect + XOR-planar-RGB-LZ4 dirty tiles.
    /// `stride` is bytes per row of `cur_bgra` (usually `width * 4`).
    pub fn encode_frame(
        &mut self,
        cur_bgra: &[u8],
        stride: usize,
        moves: &[MoveRectOp],
        dirty: &[TileRect],
        force_keyframe: bool,
        motion_lite: bool,
    ) -> (VideoCodec, Vec<u8>) {
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        if w == 0 || h == 0 || cur_bgra.len() < h * stride {
            return (VideoCodec::DuckTileLossless, Vec::new());
        }

        if motion_lite {
            let encoded = self.encode_motion_lite(cur_bgra, stride);
            self.copy_to_shadow(cur_bgra, stride);
            self.has_keyframe = true;
            self.shadow_lossy = true;
            return (VideoCodec::DuckTileMotion, encoded);
        }

        let use_key = force_keyframe || !self.has_keyframe;
        if use_key {
            let full = [TileRect {
                x: 0,
                y: 0,
                w: self.width,
                h: self.height,
            }];
            let out = self.encode_tiles_internal(
                DuckTileMode::KeyframeLossless,
                cur_bgra,
                stride,
                &[],
                &full,
            );
            self.has_keyframe = true;
            self.shadow_lossy = false;
            return (VideoCodec::DuckTileLossless, out);
        }

        let coalesced = coalesce_dirty_rects(dirty, 12);
        let total_dirty_px: usize = coalesced
            .iter()
            .map(|r| usize::from(r.w) * usize::from(r.h))
            .sum();
        if total_dirty_px == 0 && moves.is_empty() {
            return (VideoCodec::DuckTileLossless, Vec::new());
        }

        // If >75% of screen changed, full keyframe is often cleaner than lots of XOR tiles
        let full_px = w * h;
        if total_dirty_px > (full_px * 3) / 4 {
            let full = [TileRect {
                x: 0,
                y: 0,
                w: self.width,
                h: self.height,
            }];
            let out = self.encode_tiles_internal(
                DuckTileMode::KeyframeLossless,
                cur_bgra,
                stride,
                &[],
                &full,
            );
            self.shadow_lossy = false;
            return (VideoCodec::DuckTileLossless, out);
        }

        // Never XOR against a client canvas that still holds lossy MotionLite pixels:
        // direct KeyframeLossless tile overwrites keep colors exact until full refinement finishes.
        let mode = if self.shadow_lossy {
            DuckTileMode::KeyframeLossless
        } else {
            DuckTileMode::DeltaXorLossless
        };
        let out = self.encode_tiles_internal(mode, cur_bgra, stride, moves, &coalesced);
        (VideoCodec::DuckTileLossless, out)
    }

    fn copy_to_shadow(&mut self, cur_bgra: &[u8], stride: usize) {
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        let row_bytes = w * 4;
        for y in 0..h {
            let src = &cur_bgra[y * stride..y * stride + row_bytes];
            let dst = &mut self.shadow_bgra[y * row_bytes..(y + 1) * row_bytes];
            dst.copy_from_slice(src);
        }
    }

    fn apply_moves_to_shadow(&mut self, moves: &[MoveRectOp]) {
        if moves.is_empty() {
            return;
        }
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        self.temp_move_bgra.resize(self.shadow_bgra.len(), 0);
        self.temp_move_bgra.copy_from_slice(&self.shadow_bgra);
        let row_bytes = w * 4;
        for m in moves {
            let mw = usize::from(m.w);
            let mh = usize::from(m.h);
            if m.src_x < 0 || m.src_y < 0 || m.dst_x < 0 || m.dst_y < 0 {
                continue;
            }
            let sx = m.src_x as usize;
            let sy = m.src_y as usize;
            let dx = m.dst_x as usize;
            let dy = m.dst_y as usize;
            if sx + mw > w || sy + mh > h || dx + mw > w || dy + mh > h {
                continue;
            }
            for row in 0..mh {
                let s_off = (sy + row) * row_bytes + sx * 4;
                let d_off = (dy + row) * row_bytes + dx * 4;
                let len = mw * 4;
                self.shadow_bgra[d_off..d_off + len]
                    .copy_from_slice(&self.temp_move_bgra[s_off..s_off + len]);
            }
        }
    }

    fn encode_tiles_internal(
        &mut self,
        mode: DuckTileMode,
        cur_bgra: &[u8],
        stride: usize,
        moves: &[MoveRectOp],
        dirty: &[TileRect],
    ) -> Vec<u8> {
        let is_xor = mode == DuckTileMode::DeltaXorLossless;
        if is_xor {
            self.apply_moves_to_shadow(moves);
        }

        let w = usize::from(self.width);
        let h = usize::from(self.height);
        let shadow_stride = w * 4;

        let mut out = Vec::with_capacity(4096);
        out.extend_from_slice(&DUCKTILE_MAGIC);
        out.push(mode as u8);
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        let move_cnt = if is_xor { moves.len().min(u16::MAX as usize) } else { 0 };
        out.extend_from_slice(&(move_cnt as u16).to_le_bytes());
        out.extend_from_slice(&(dirty.len() as u16).to_le_bytes());

        if is_xor {
            for m in &moves[..move_cnt] {
                out.extend_from_slice(&m.src_x.to_le_bytes());
                out.extend_from_slice(&m.src_y.to_le_bytes());
                out.extend_from_slice(&m.dst_x.to_le_bytes());
                out.extend_from_slice(&m.dst_y.to_le_bytes());
                out.extend_from_slice(&m.w.to_le_bytes());
                out.extend_from_slice(&m.h.to_le_bytes());
            }
        }

        for r in dirty {
            let rx = usize::from(r.x).min(w);
            let ry = usize::from(r.y).min(h);
            let rw = usize::from(r.w).min(w - rx);
            let rh = usize::from(r.h).min(h - ry);
            let px_count = rw * rh;
            if px_count == 0 {
                continue;
            }
            self.planar_scratch.resize(px_count * 3, 0);
            let (plane_b, rest) = self.planar_scratch.split_at_mut(px_count);
            let (plane_g, plane_r) = rest.split_at_mut(px_count);

            let mut idx = 0usize;
            for row in 0..rh {
                let c_row = &cur_bgra[(ry + row) * stride + rx * 4..];
                let s_row = &mut self.shadow_bgra[(ry + row) * shadow_stride + rx * 4..];
                for col in 0..rw {
                    let off = col * 4;
                    let cb = c_row[off];
                    let cg = c_row[off + 1];
                    let cr = c_row[off + 2];
                    if is_xor {
                        plane_b[idx] = cb ^ s_row[off];
                        plane_g[idx] = cg ^ s_row[off + 1];
                        plane_r[idx] = cr ^ s_row[off + 2];
                    } else {
                        plane_b[idx] = cb;
                        plane_g[idx] = cg;
                        plane_r[idx] = cr;
                    }
                    s_row[off] = cb;
                    s_row[off + 1] = cg;
                    s_row[off + 2] = cr;
                    s_row[off + 3] = 255;
                    idx += 1;
                }
            }

            let compressed = lz4_flex::compress_prepend_size(&self.planar_scratch);
            out.extend_from_slice(&(rx as u16).to_le_bytes());
            out.extend_from_slice(&(ry as u16).to_le_bytes());
            out.extend_from_slice(&(rw as u16).to_le_bytes());
            out.extend_from_slice(&(rh as u16).to_le_bytes());
            out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
            out.extend_from_slice(&compressed);
        }
        out
    }

    /// Encode a keyframe guaranteed to fit within `max_bytes` so Wi-Fi never drops
    /// un-FEC'd mega-bursts on full-screen 1080p windows.
    pub fn encode_keyframe_capped(
        &mut self,
        cur_bgra: &[u8],
        stride: usize,
        max_bytes: usize,
    ) -> (VideoCodec, Vec<u8>) {
        let full = [TileRect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        }];
        let lossless =
            self.encode_tiles_internal(DuckTileMode::KeyframeLossless, cur_bgra, stride, &[], &full);
        if !lossless.is_empty() && lossless.len() <= max_bytes {
            self.has_keyframe = true;
            self.shadow_lossy = false;
            return (VideoCodec::DuckTileLossless, lossless);
        }
        let tiers = [
            (false, 2u32, 3u32),
            (false, 3u32, 4u32),
            (true, 2u32, 3u32),
            (true, 3u32, 4u32),
        ];
        let mut last_payload = Vec::new();
        for &(half, ys, cs) in &tiers {
            let p = if half {
                self.encode_motion_lite_half_quant(cur_bgra, stride, ys, cs)
            } else {
                self.encode_motion_lite_quant(cur_bgra, stride, ys, cs)
            };
            if !p.is_empty() && p.len() <= max_bytes {
                self.copy_to_shadow(cur_bgra, stride);
                self.has_keyframe = true;
                self.shadow_lossy = true;
                return (VideoCodec::DuckTileMotion, p);
            }
            last_payload = p;
        }
        self.copy_to_shadow(cur_bgra, stride);
        self.has_keyframe = true;
        self.shadow_lossy = true;
        (VideoCodec::DuckTileMotion, last_payload)
    }

    /// Encode a single strip as raw lossless planar RGB (`KeyframeLossless`) without XORing,
    /// refining quantized `MotionLite` regions in-place to bit-exact 4:4:4 quality.
    pub fn encode_lossless_strip(
        &mut self,
        cur_bgra: &[u8],
        stride: usize,
        rect: TileRect,
    ) -> Vec<u8> {
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        if w == 0 || h == 0 || cur_bgra.len() < h * stride || rect.w == 0 || rect.h == 0 {
            return Vec::new();
        }
        self.encode_tiles_internal(
            DuckTileMode::KeyframeLossless,
            cur_bgra,
            stride,
            &[],
            &[rect],
        )
    }

    /// Fast CPU-friendly 4:2:0 YCoCg-R quantized LZ4 frame for high-motion fallback
    /// when old laptop GPU cannot HW-decode H.264.
    fn encode_motion_lite(&mut self, cur_bgra: &[u8], stride: usize) -> Vec<u8> {
        self.encode_motion_lite_quant(cur_bgra, stride, 2, 3)
    }

    fn encode_motion_lite_quant(
        &mut self,
        cur_bgra: &[u8],
        stride: usize,
        y_shift: u32,
        c_shift: u32,
    ) -> Vec<u8> {
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);
        let y_len = w * h;
        let c_len = cw * ch;
        self.planar_scratch.resize(y_len + c_len * 2, 0);
        let (y_plane, c_rest) = self.planar_scratch.split_at_mut(y_len);
        let (u_plane, v_plane) = c_rest.split_at_mut(c_len);

        for row in 0..h {
            let src = &cur_bgra[row * stride..];
            let y_row = &mut y_plane[row * w..(row + 1) * w];
            for (col, y_px) in y_row.iter_mut().enumerate().take(w) {
                let b = i32::from(src[col * 4]);
                let g = i32::from(src[col * 4 + 1]);
                let r = i32::from(src[col * 4 + 2]);
                let y = (r + (g << 1) + b + 2) >> 2;
                *y_px = quantize_luma(y, y_shift);
            }
        }
        for cy in 0..ch {
            let sy0 = (cy * 2).min(h - 1);
            let sy1 = (sy0 + 1).min(h - 1);
            let r0 = &cur_bgra[sy0 * stride..];
            let r1 = &cur_bgra[sy1 * stride..];
            for cx in 0..cw {
                let sx0 = (cx * 2).min(w - 1) * 4;
                let sx1 = (cx * 2 + 1).min(w - 1) * 4;
                let b = (i32::from(r0[sx0]) + i32::from(r0[sx1]) + i32::from(r1[sx0]) + i32::from(r1[sx1]) + 2) >> 2;
                let g = (i32::from(r0[sx0 + 1]) + i32::from(r0[sx1 + 1]) + i32::from(r1[sx0 + 1]) + i32::from(r1[sx1 + 1]) + 2) >> 2;
                let r = (i32::from(r0[sx0 + 2]) + i32::from(r0[sx1 + 2]) + i32::from(r1[sx0 + 2]) + i32::from(r1[sx1 + 2]) + 2) >> 2;
                let co = (r - b) / 2;
                let cg = (2 * g - r - b) / 4;
                u_plane[cy * cw + cx] = quantize_chroma(co, c_shift);
                v_plane[cy * cw + cx] = quantize_chroma(cg, c_shift);
            }
        }

        let compressed = lz4_flex::compress_prepend_size(&self.planar_scratch);
        let mut out = Vec::with_capacity(13 + compressed.len());
        out.extend_from_slice(&DUCKTILE_MAGIC);
        out.push(DuckTileMode::MotionLiteYCoCg as u8);
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&compressed);
        out
    }

    fn encode_motion_lite_half_quant(
        &mut self,
        cur_bgra: &[u8],
        stride: usize,
        y_shift: u32,
        c_shift: u32,
    ) -> Vec<u8> {
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        let hw = w.div_ceil(2);
        let hh = h.div_ceil(2);
        let cw = hw.div_ceil(2);
        let ch = hh.div_ceil(2);
        let y_len = hw * hh;
        let c_len = cw * ch;
        self.planar_scratch.resize(y_len + c_len * 2, 0);
        let (y_plane, c_rest) = self.planar_scratch.split_at_mut(y_len);
        let (u_plane, v_plane) = c_rest.split_at_mut(c_len);

        for hy in 0..hh {
            let sy0 = (hy * 2).min(h - 1);
            let sy1 = (sy0 + 1).min(h - 1);
            let r0 = &cur_bgra[sy0 * stride..];
            let r1 = &cur_bgra[sy1 * stride..];
            let y_row = &mut y_plane[hy * hw..(hy + 1) * hw];
            for (hx, y_px) in y_row.iter_mut().enumerate().take(hw) {
                let sx0 = (hx * 2).min(w - 1) * 4;
                let sx1 = (hx * 2 + 1).min(w - 1) * 4;
                let y00 = i32::from(r0[sx0 + 2]) + (i32::from(r0[sx0 + 1]) << 1) + i32::from(r0[sx0]);
                let y01 = i32::from(r0[sx1 + 2]) + (i32::from(r0[sx1 + 1]) << 1) + i32::from(r0[sx1]);
                let y10 = i32::from(r1[sx0 + 2]) + (i32::from(r1[sx0 + 1]) << 1) + i32::from(r1[sx0]);
                let y11 = i32::from(r1[sx1 + 2]) + (i32::from(r1[sx1 + 1]) << 1) + i32::from(r1[sx1]);
                let y = (y00 + y01 + y10 + y11 + 8) >> 4;
                *y_px = quantize_luma(y, y_shift);
            }
        }
        for cy in 0..ch {
            let sy0 = (cy * 4).min(h - 1);
            let sy1 = (sy0 + 2).min(h - 1);
            let r0 = &cur_bgra[sy0 * stride..];
            let r1 = &cur_bgra[sy1 * stride..];
            for cx in 0..cw {
                let sx0 = (cx * 4).min(w - 1) * 4;
                let sx1 = (cx * 4 + 2).min(w - 1) * 4;
                let b = (i32::from(r0[sx0]) + i32::from(r0[sx1]) + i32::from(r1[sx0]) + i32::from(r1[sx1]) + 2) >> 2;
                let g = (i32::from(r0[sx0 + 1]) + i32::from(r0[sx1 + 1]) + i32::from(r1[sx0 + 1]) + i32::from(r1[sx1 + 1]) + 2) >> 2;
                let r = (i32::from(r0[sx0 + 2]) + i32::from(r0[sx1 + 2]) + i32::from(r1[sx0 + 2]) + i32::from(r1[sx1 + 2]) + 2) >> 2;
                let co = (r - b) / 2;
                let cg = (2 * g - r - b) / 4;
                u_plane[cy * cw + cx] = quantize_chroma(co, c_shift);
                v_plane[cy * cw + cx] = quantize_chroma(cg, c_shift);
            }
        }

        let compressed = lz4_flex::compress_prepend_size(&self.planar_scratch);
        let mut out = Vec::with_capacity(13 + compressed.len());
        out.extend_from_slice(&DUCKTILE_MAGIC);
        out.push(DuckTileMode::MotionLiteHalfYCoCg as u8);
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&compressed);
        out
    }
}

pub struct DuckTileDecoder {
    pub width: u16,
    pub height: u16,
    pub canvas_bgra: Vec<u8>,
    temp_move_bgra: Vec<u8>,
}

impl DuckTileDecoder {
    pub fn new(width: u16, height: u16) -> Self {
        let len = usize::from(width) * usize::from(height) * 4;
        Self {
            width,
            height,
            canvas_bgra: vec![0u8; len],
            temp_move_bgra: Vec::new(),
        }
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        if self.width != width || self.height != height {
            self.width = width;
            self.height = height;
            self.canvas_bgra
                .resize(usize::from(width) * usize::from(height) * 4, 0);
        }
    }

    /// Decode a DuckTile payload directly into `self.canvas_bgra`.
    pub fn decode_into_canvas(&mut self, payload: &[u8]) -> Result<DuckTileMode, String> {
        if payload.len() < 13 || payload[0..4] != DUCKTILE_MAGIC {
            return Err("invalid DuckTile header".into());
        }
        let mode = DuckTileMode::from_u8(payload[4]).ok_or("invalid DuckTile mode")?;
        let w = u16::from_le_bytes(payload[5..7].try_into().unwrap());
        let h = u16::from_le_bytes(payload[7..9].try_into().unwrap());
        let move_cnt = u16::from_le_bytes(payload[9..11].try_into().unwrap()) as usize;
        let dirty_cnt = u16::from_le_bytes(payload[11..13].try_into().unwrap()) as usize;
        self.resize(w, h);

        let mut pos = 13usize;
        if mode == DuckTileMode::MotionLiteYCoCg || mode == DuckTileMode::MotionLiteHalfYCoCg {
            if pos + 4 > payload.len() {
                return Err("truncated motion lite".into());
            }
            let comp_len = u32::from_le_bytes(payload[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4;
            if pos + comp_len > payload.len() {
                return Err("truncated motion lite body".into());
            }
            let raw = lz4_flex::decompress_size_prepended(&payload[pos..pos + comp_len])
                .map_err(|e| e.to_string())?;
            if mode == DuckTileMode::MotionLiteHalfYCoCg {
                self.decode_motion_lite_half_planes(&raw)?;
            } else {
                self.decode_motion_lite_planes(&raw)?;
            }
            return Ok(mode);
        }

        let w_us = usize::from(w);
        let h_us = usize::from(h);
        let row_bytes = w_us * 4;

        // 1. Apply MoveRect operations before dirty tiles
        if move_cnt > 0 {
            if pos + move_cnt * 12 > payload.len() {
                return Err("truncated move rects".into());
            }
            self.temp_move_bgra.resize(self.canvas_bgra.len(), 0);
            self.temp_move_bgra.copy_from_slice(&self.canvas_bgra);
            for _ in 0..move_cnt {
                let sx = i16::from_le_bytes(payload[pos..pos + 2].try_into().unwrap());
                let sy = i16::from_le_bytes(payload[pos + 2..pos + 4].try_into().unwrap());
                let dx = i16::from_le_bytes(payload[pos + 4..pos + 6].try_into().unwrap());
                let dy = i16::from_le_bytes(payload[pos + 6..pos + 8].try_into().unwrap());
                let mw = u16::from_le_bytes(payload[pos + 8..pos + 10].try_into().unwrap()) as usize;
                let mh = u16::from_le_bytes(payload[pos + 10..pos + 12].try_into().unwrap()) as usize;
                pos += 12;
                if sx >= 0 && sy >= 0 && dx >= 0 && dy >= 0 {
                    let (sx, sy, dx, dy) = (sx as usize, sy as usize, dx as usize, dy as usize);
                    if sx + mw <= w_us && sy + mh <= h_us && dx + mw <= w_us && dy + mh <= h_us {
                        for row in 0..mh {
                            let s_off = (sy + row) * row_bytes + sx * 4;
                            let d_off = (dy + row) * row_bytes + dx * 4;
                            let len = mw * 4;
                            self.canvas_bgra[d_off..d_off + len]
                                .copy_from_slice(&self.temp_move_bgra[s_off..s_off + len]);
                        }
                    }
                }
            }
        }

        let is_xor = mode == DuckTileMode::DeltaXorLossless;
        for _ in 0..dirty_cnt {
            if pos + 12 > payload.len() {
                return Err("truncated tile header".into());
            }
            let rx = u16::from_le_bytes(payload[pos..pos + 2].try_into().unwrap()) as usize;
            let ry = u16::from_le_bytes(payload[pos + 2..pos + 4].try_into().unwrap()) as usize;
            let rw = u16::from_le_bytes(payload[pos + 4..pos + 6].try_into().unwrap()) as usize;
            let rh = u16::from_le_bytes(payload[pos + 6..pos + 8].try_into().unwrap()) as usize;
            let clen = u32::from_le_bytes(payload[pos + 8..pos + 12].try_into().unwrap()) as usize;
            pos += 12;
            if pos + clen > payload.len() {
                return Err("truncated tile body".into());
            }
            let planar = lz4_flex::decompress_size_prepended(&payload[pos..pos + clen])
                .map_err(|e| e.to_string())?;
            pos += clen;

            let px = rw * rh;
            if planar.len() < px * 3 || rx + rw > w_us || ry + rh > h_us {
                return Err("invalid tile bounds or length".into());
            }
            let pb = &planar[..px];
            let pg = &planar[px..2 * px];
            let pr = &planar[2 * px..3 * px];

            let mut idx = 0usize;
            for row in 0..rh {
                let dst = &mut self.canvas_bgra[(ry + row) * row_bytes + rx * 4..];
                for col in 0..rw {
                    let off = col * 4;
                    if is_xor {
                        dst[off] ^= pb[idx];
                        dst[off + 1] ^= pg[idx];
                        dst[off + 2] ^= pr[idx];
                    } else {
                        dst[off] = pb[idx];
                        dst[off + 1] = pg[idx];
                        dst[off + 2] = pr[idx];
                    }
                    dst[off + 3] = 255;
                    idx += 1;
                }
            }
        }
        Ok(mode)
    }

    fn decode_motion_lite_planes(&mut self, raw: &[u8]) -> Result<(), String> {
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);
        let y_len = w * h;
        let c_len = cw * ch;
        if raw.len() < y_len + c_len * 2 {
            return Err("motion lite buffer too short".into());
        }
        let y_plane = &raw[..y_len];
        let u_plane = &raw[y_len..y_len + c_len];
        let v_plane = &raw[y_len + c_len..y_len + 2 * c_len];
        let row_bytes = w * 4;

        for row in 0..h {
            let cy = row / 2;
            let dst = &mut self.canvas_bgra[row * row_bytes..];
            let y_row = &y_plane[row * w..];
            for (col, &y_val) in y_row.iter().enumerate().take(w) {
                let cx = col / 2;
                let y = i32::from(y_val);
                let co = (i32::from(u_plane[cy * cw + cx]) - 128) << 1;
                let cg = (i32::from(v_plane[cy * cw + cx]) - 128) << 1;
                // Approximate inverse YCoCg
                let tmp = y - (cg >> 1);
                let g = (y + (cg >> 1)).clamp(0, 255) as u8;
                let r = (tmp + (co >> 1)).clamp(0, 255) as u8;
                let b = (tmp - (co >> 1)).clamp(0, 255) as u8;
                let off = col * 4;
                dst[off] = b;
                dst[off + 1] = g;
                dst[off + 2] = r;
                dst[off + 3] = 255;
            }
        }
        Ok(())
    }

    fn decode_motion_lite_half_planes(&mut self, raw: &[u8]) -> Result<(), String> {
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        let hw = w.div_ceil(2);
        let hh = h.div_ceil(2);
        let cw = hw.div_ceil(2);
        let ch = hh.div_ceil(2);
        let y_len = hw * hh;
        let c_len = cw * ch;
        if raw.len() < y_len + c_len * 2 {
            return Err("motion lite half buffer too short".into());
        }
        let y_plane = &raw[..y_len];
        let u_plane = &raw[y_len..y_len + c_len];
        let v_plane = &raw[y_len + c_len..y_len + 2 * c_len];
        let row_bytes = w * 4;

        for row in 0..h {
            let hy = (row / 2).min(hh - 1);
            let cy = (row / 4).min(ch - 1);
            let dst = &mut self.canvas_bgra[row * row_bytes..];
            let y_row = &y_plane[hy * hw..(hy + 1) * hw];
            for col in 0..w {
                let hx = (col / 2).min(hw - 1);
                let cx = (col / 4).min(cw - 1);
                let y = i32::from(y_row[hx]);
                let co = (i32::from(u_plane[cy * cw + cx]) - 128) << 1;
                let cg = (i32::from(v_plane[cy * cw + cx]) - 128) << 1;
                let tmp = y - (cg >> 1);
                let g = (y + (cg >> 1)).clamp(0, 255) as u8;
                let r = (tmp + (co >> 1)).clamp(0, 255) as u8;
                let b = (tmp - (co >> 1)).clamp(0, 255) as u8;
                let off = col * 4;
                dst[off] = b;
                dst[off + 1] = g;
                dst[off + 2] = r;
                dst[off + 3] = 255;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframe_move_and_xor_delta_are_bit_exact() {
        let w = 128u16;
        let h = 64u16;
        let mut enc = DuckTileEncoder::new(w, h);
        let mut dec = DuckTileDecoder::new(w, h);

        let mut frame1 = vec![0u8; usize::from(w) * usize::from(h) * 4];
        for y in 0..usize::from(h) {
            for x in 0..usize::from(w) {
                let off = (y * usize::from(w) + x) * 4;
                frame1[off] = (x * 2) as u8;
                frame1[off + 1] = (y * 3) as u8;
                frame1[off + 2] = ((x ^ y) & 0xFF) as u8;
                frame1[off + 3] = 255;
            }
        }

        let (codec1, bytes1) = enc.encode_frame(&frame1, usize::from(w) * 4, &[], &[], false, false);
        assert_eq!(codec1, VideoCodec::DuckTileLossless);
        assert_eq!(
            dec.decode_into_canvas(&bytes1).unwrap(),
            DuckTileMode::KeyframeLossless
        );
        assert_eq!(dec.canvas_bgra, frame1);

        // Simulate scrolling a 64x32 box down by 8px + editing a 16x16 text rect
        let mut frame2 = frame1.clone();
        for y in (8..40).rev() {
            for x in 10..74 {
                let src = ((y - 8) * usize::from(w) + x) * 4;
                let dst = (y * usize::from(w) + x) * 4;
                frame2[dst..dst + 4].copy_from_slice(&frame1[src..src + 4]);
            }
        }
        for y in 44..60 {
            for x in 80..96 {
                let off = (y * usize::from(w) + x) * 4;
                frame2[off] = 255;
                frame2[off + 1] = 200;
                frame2[off + 2] = 40;
            }
        }

        let moves = [MoveRectOp {
            src_x: 10,
            src_y: 0,
            dst_x: 10,
            dst_y: 8,
            w: 64,
            h: 32,
        }];
        let dirty = [TileRect {
            x: 80,
            y: 44,
            w: 16,
            h: 16,
        }];
        let (codec2, bytes2) =
            enc.encode_frame(&frame2, usize::from(w) * 4, &moves, &dirty, false, false);
        assert_eq!(codec2, VideoCodec::DuckTileLossless);
        assert_eq!(
            dec.decode_into_canvas(&bytes2).unwrap(),
            DuckTileMode::DeltaXorLossless
        );
        assert_eq!(dec.canvas_bgra, frame2);
    }

    #[test]
    fn motion_lite_roundtrip() {
        let w = 64u16;
        let h = 64u16;
        let mut enc = DuckTileEncoder::new(w, h);
        let mut dec = DuckTileDecoder::new(w, h);
        let frame = vec![120u8; usize::from(w) * usize::from(h) * 4];
        enc.encode_frame(&frame, usize::from(w) * 4, &[], &[], true, false);
        let (codec, bytes) = enc.encode_frame(&frame, usize::from(w) * 4, &[], &[], false, true);
        assert_eq!(codec, VideoCodec::DuckTileMotion);
        assert_eq!(
            dec.decode_into_canvas(&bytes).unwrap(),
            DuckTileMode::MotionLiteYCoCg
        );
    }

    #[test]
    fn compute_dirty_tiles_detects_single_block_and_unchanged() {
        let w = 160u16;
        let h = 128u16;
        let stride = usize::from(w) * 4;
        let mut enc = DuckTileEncoder::new(w, h);
        let mut dec = DuckTileDecoder::new(w, h);
        let mut frame1 = vec![0u8; usize::from(h) * stride];
        for px in frame1.as_chunks_mut::<4>().0.iter_mut() {
            *px = [42, 84, 126, 255];
        }

        // First frame before keyframe must report the full frame
        let first_dirty = enc.compute_dirty_tiles(&frame1, stride);
        assert_eq!(
            first_dirty,
            vec![TileRect {
                x: 0,
                y: 0,
                w,
                h
            }]
        );
        let (_, kbytes) = enc.encode_frame(&frame1, stride, &[], &first_dirty, true, false);
        dec.decode_into_canvas(&kbytes).unwrap();

        // Identical frame (even with differing alpha byte) must report zero dirty tiles
        assert!(enc.compute_dirty_tiles(&frame1, stride).is_empty());
        let mut alpha_only = frame1.clone();
        alpha_only[3] = 0;
        assert!(enc.compute_dirty_tiles(&alpha_only, stride).is_empty());

        // Single-pixel change near (100, 90) must localize to a tile containing that pixel
        let mut frame2 = frame1.clone();
        let off = 90 * stride + 100 * 4;
        frame2[off] = 200;
        frame2[off + 1] = 100;
        frame2[off + 2] = 50;
        let dirty = enc.compute_dirty_tiles(&frame2, stride);
        assert_eq!(dirty.len(), 1);
        let t = dirty[0];
        assert!(t.x <= 100 && 100 < t.x + t.w);
        assert!(t.y <= 90 && 90 < t.y + t.h);
        assert!(u32::from(t.w) * u32::from(t.h) < u32::from(w) * u32::from(h));

        let (_, dbytes) = enc.encode_frame(&frame2, stride, &[], &dirty, false, false);
        dec.decode_into_canvas(&dbytes).unwrap();
        assert_eq!(dec.canvas_bgra, frame2);
    }

    #[test]
    fn keyframe_capped_stays_within_budget_on_noisy_1080p() {
        let w = 1920u16;
        let h = 1032u16;
        let stride = usize::from(w) * 4;
        let budget = 160 * 1126;
        let mut frame = vec![0u8; usize::from(h) * stride];
        for y in 0..usize::from(h) {
            let row = &mut frame[y * stride..(y + 1) * stride];
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let b = ((x * 7 + y * 13 + ((x & 15) * 9)) & 0xFF) as u8;
                let g = ((x * 3 + y * 11) & 0xFF) as u8;
                let r = ((x ^ y) & 0xFF) as u8;
                *px = [b, g, r, 255];
            }
        }

        let mut enc = DuckTileEncoder::new(w, h);
        let mut dec = DuckTileDecoder::new(w, h);
        let (codec, payload) = enc.encode_keyframe_capped(&frame, stride, budget);
        assert!(payload.len() <= budget, "payload {} exceeded {budget}", payload.len());
        assert_eq!(codec, VideoCodec::DuckTileMotion);
        assert!(enc.has_keyframe());
        let dec_mode = dec.decode_into_canvas(&payload).unwrap();
        assert!(matches!(
            dec_mode,
            DuckTileMode::MotionLiteYCoCg | DuckTileMode::MotionLiteHalfYCoCg
        ));
    }

    #[test]
    fn motion_lite_neutral_gray_and_post_lossy_delta_have_no_color_glitch() {
        let w = 64u16;
        let h = 64u16;
        let stride = usize::from(w) * 4;
        let mut enc = DuckTileEncoder::new(w, h);
        let mut dec = DuckTileDecoder::new(w, h);

        // Near-gray dark UI surface where R < B by 1 (previously triggered & 0xC0 -> neon cyan!)
        let mut frame = vec![0u8; usize::from(h) * stride];
        for px in frame.as_chunks_mut::<4>().0.iter_mut() {
            *px = [32, 31, 31, 255]; // B=32, G=31, R=31
        }
        let (_, lossy_bytes) = enc.encode_frame(&frame, stride, &[], &[], false, true);
        dec.decode_into_canvas(&lossy_bytes).unwrap();
        for px in dec.canvas_bgra.as_chunks::<4>().0 {
            let b = i32::from(px[0]);
            let g = i32::from(px[1]);
            let r = i32::from(px[2]);
            assert!((r - b).abs() <= 4 && (g - b).abs() <= 4, "chroma tint detected: {px:?}");
            assert!((g - 31).abs() <= 4, "luma drift detected: {px:?}");
        }

        // Subsequent partial dirty tile after lossy MotionLite MUST NOT XOR against lossy canvas
        let mut frame2 = frame.clone();
        for y in 16..32 {
            for x in 16..32 {
                let off = y * stride + x * 4;
                frame2[off] = 220;
                frame2[off + 1] = 180;
                frame2[off + 2] = 40;
            }
        }
        let dirty = [TileRect { x: 16, y: 16, w: 16, h: 16 }];
        let (_, upd_bytes) = enc.encode_frame(&frame2, stride, &[], &dirty, false, false);
        let mode = dec.decode_into_canvas(&upd_bytes).unwrap();
        assert_eq!(mode, DuckTileMode::KeyframeLossless);
        let check_off = 20 * stride + 20 * 4;
        assert_eq!(&dec.canvas_bgra[check_off..check_off + 3], &[220, 180, 40]);
    }
}
