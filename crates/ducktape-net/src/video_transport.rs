use crate::socket_opts::{
    BoostThreadGuard, HighResTimer, QosClass, QosFlowGuard, sleep_precise_us, tune_udp_socket,
};
use ducktape_crypto::SessionCipher;
use ducktape_protocol::{MAX_UDP_PAYLOAD, VideoChunkHeader, VideoCodec};
use reed_solomon_erasure::galois_8::ReedSolomon;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const HEADER_AND_CRYPTO_OVERHEAD: usize = VideoChunkHeader::WIRE_LEN + 8 + 16; // 54 bytes
pub const VIDEO_SHARD_PAYLOAD: usize = MAX_UDP_PAYLOAD - HEADER_AND_CRYPTO_OVERHEAD; // 1126 bytes

#[derive(Clone, Debug)]
pub struct DecodedVideoFrame {
    pub frame_id: u32,
    pub tile_gen: u32,
    pub codec: VideoCodec,
    pub flags: u8,
    pub width: u16,
    pub height: u16,
    pub cursor_x: i16,
    pub cursor_y: i16,
    pub payload: Vec<u8>,
    pub fec_recovered: u32,
}

/// Split an encoded frame into padded equal-size data shards + optional Reed-Solomon parity shards.
#[allow(clippy::too_many_arguments)]
pub fn packetize_with_fec(
    frame_id: u32,
    tile_gen: u32,
    codec: VideoCodec,
    flags: u8,
    width: u16,
    height: u16,
    cursor_x: i16,
    cursor_y: i16,
    payload: &[u8],
    fec_percent: u8,
) -> Vec<Vec<u8>> {
    if payload.is_empty() {
        return Vec::new();
    }
    let data_chunks = payload.len().div_ceil(VIDEO_SHARD_PAYLOAD);
    // Cap RS total shards <= 254 to stay within GF(2^8) limit (255).
    let parity_chunks = if data_chunks >= 3 && fec_percent > 0 && data_chunks <= 200 {
        ((data_chunks * usize::from(fec_percent)).div_ceil(100))
            .clamp(1, (254 - data_chunks).min(40))
    } else {
        0
    };

    let shard_len = if data_chunks == 1 {
        payload.len()
    } else {
        VIDEO_SHARD_PAYLOAD
    };

    let mut shards: Vec<Vec<u8>> = Vec::with_capacity(data_chunks + parity_chunks);
    for i in 0..data_chunks {
        let start = i * VIDEO_SHARD_PAYLOAD;
        let end = (start + VIDEO_SHARD_PAYLOAD).min(payload.len());
        let mut s = vec![0u8; shard_len];
        let slice = &payload[start..end];
        s[..slice.len()].copy_from_slice(slice);
        shards.push(s);
    }

    if parity_chunks > 0 {
        for _ in 0..parity_chunks {
            shards.push(vec![0u8; shard_len]);
        }
        if let Ok(rs) = ReedSolomon::new(data_chunks, parity_chunks) {
            let _ = rs.encode(&mut shards);
        }
    }

    let mut packets = Vec::with_capacity(shards.len());
    let mut hdr_buf = [0u8; VideoChunkHeader::WIRE_LEN];
    for (idx, shard) in shards.into_iter().enumerate() {
        let hdr = VideoChunkHeader {
            codec,
            flags,
            frame_id,
            tile_gen,
            chunk_idx: idx as u16,
            data_chunks: data_chunks as u16,
            parity_chunks: parity_chunks as u16,
            frame_len: payload.len() as u32,
            width,
            height,
            cursor_x,
            cursor_y,
        };
        hdr.encode_into(&mut hdr_buf).unwrap();
        let mut pkt = Vec::with_capacity(VideoChunkHeader::WIRE_LEN + shard.len());
        pkt.extend_from_slice(&hdr_buf);
        pkt.extend_from_slice(&shard);
        packets.push(pkt);
    }
    packets
}

pub struct VideoSender {
    sock: UdpSocket,
    peer_addr: SocketAddr,
    cipher: SessionCipher,
    timer: Option<HighResTimer>,
    _qos: Option<QosFlowGuard>,
    frame_id: u32,
    sealed_buf: Vec<u8>,
}

impl VideoSender {
    pub fn connect(bind_port: u16, peer_addr: SocketAddr, cipher: SessionCipher) -> io::Result<Self> {
        let sock = UdpSocket::bind(("0.0.0.0", bind_port))?;
        tune_udp_socket(&sock, 1024 * 1024, 256 * 1024, Some(100), None)?;
        let qos = QosFlowGuard::attach(&sock, peer_addr, QosClass::AudioVideo);
        Ok(Self {
            sock,
            peer_addr,
            cipher,
            timer: HighResTimer::new(),
            _qos: qos,
            frame_id: 1,
            sealed_buf: vec![0u8; MAX_UDP_PAYLOAD + 64],
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_frame(
        &mut self,
        tile_gen: u32,
        codec: VideoCodec,
        flags: u8,
        width: u16,
        height: u16,
        cursor_x: i16,
        cursor_y: i16,
        payload: &[u8],
        fec_percent: u8,
    ) -> io::Result<usize> {
        let fid = self.frame_id;
        self.frame_id = self.frame_id.wrapping_add(1).max(1);
        let packets = packetize_with_fec(
            fid,
            tile_gen,
            codec,
            flags,
            width,
            height,
            cursor_x,
            cursor_y,
            payload,
            fec_percent,
        );
        let total = packets.len();
        if total == 0 {
            return Ok(0);
        }

        // Pace larger frames over Wi-Fi so router queues don't stall mouse input or drop bursts.
        let pace_us = if total > 40 {
            450
        } else if total > 24 {
            350
        } else if total > 8 {
            (2000 / total as u64).clamp(60, 250)
        } else {
            0
        };
        let mut bytes_sent = 0usize;
        for (idx, pkt) in packets.iter().enumerate() {
            let need = 8 + pkt.len() + 16;
            if self.sealed_buf.len() < need {
                self.sealed_buf.resize(need, 0);
            }
            if let Ok(sn) = self.cipher.seal_next(b"dt-vid", pkt, &mut self.sealed_buf) {
                self.sock.send_to(&self.sealed_buf[..sn], self.peer_addr)?;
                bytes_sent += sn;
            }
            if pace_us > 0 && idx + 1 < total {
                sleep_precise_us(self.timer.as_ref(), pace_us);
            }
        }
        Ok(bytes_sent)
    }
}

struct FrameAssembler {
    frame_id: u32,
    header: VideoChunkHeader,
    shards: Vec<Option<Vec<u8>>>,
    received_count: usize,
    shard_len: usize,
    started_at: Instant,
}

pub struct VideoAssembler {
    current: Option<FrameAssembler>,
    last_completed_frame: u32,
    pub total_fec_recovered: u32,
    pub dropped_frames: u32,
}

impl Default for VideoAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoAssembler {
    pub fn new() -> Self {
        Self {
            current: None,
            last_completed_frame: 0,
            total_fec_recovered: 0,
            dropped_frames: 0,
        }
    }

    /// Feed a decrypted video chunk; returns a completed frame immediately when ready (0-buffering).
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Option<DecodedVideoFrame> {
        let hdr = VideoChunkHeader::decode_from(chunk).ok()?;
        let data_n = usize::from(hdr.data_chunks);
        let parity_n = usize::from(hdr.parity_chunks);
        let total_n = data_n + parity_n;
        let idx = usize::from(hdr.chunk_idx);
        if data_n == 0 || idx >= total_n || hdr.frame_id <= self.last_completed_frame {
            return None;
        }
        let body = &chunk[VideoChunkHeader::WIRE_LEN..];
        if body.is_empty() {
            return None;
        }

        // Fast-path 1-packet frame
        if total_n == 1 {
            self.last_completed_frame = hdr.frame_id;
            self.current = None;
            let len = (hdr.frame_len as usize).min(body.len());
            return Some(DecodedVideoFrame {
                frame_id: hdr.frame_id,
                tile_gen: hdr.tile_gen,
                codec: hdr.codec,
                flags: hdr.flags,
                width: hdr.width,
                height: hdr.height,
                cursor_x: hdr.cursor_x,
                cursor_y: hdr.cursor_y,
                payload: body[..len].to_vec(),
                fec_recovered: 0,
            });
        }

        let replace = match &self.current {
            Some(c) if c.frame_id == hdr.frame_id => false,
            Some(c) if hdr.frame_id > c.frame_id => {
                self.dropped_frames = self.dropped_frames.saturating_add(1);
                true
            }
            Some(_) => return None, // Late chunk from superseded frame
            None => true,
        };

        if replace {
            self.current = Some(FrameAssembler {
                frame_id: hdr.frame_id,
                header: hdr,
                shards: vec![None; total_n],
                received_count: 0,
                shard_len: body.len(),
                started_at: Instant::now(),
            });
        }

        let asm = self.current.as_mut()?;
        if idx >= asm.shards.len() || body.len() != asm.shard_len {
            return None;
        }
        if asm.shards[idx].is_none() {
            asm.shards[idx] = Some(body.to_vec());
            asm.received_count += 1;
        }

        // Expire stale assembly if >450ms without finishing
        if asm.started_at.elapsed() > Duration::from_millis(450) && asm.received_count < data_n {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            self.current = None;
            return None;
        }

        if asm.received_count < data_n {
            return None;
        }

        // Check if any data shard is missing and needs Reed-Solomon reconstruction
        let missing_data = asm.shards[..data_n].iter().filter(|s| s.is_none()).count();
        let mut recovered_now = 0u32;
        if missing_data > 0 {
            if parity_n == 0 {
                return None;
            }
            let rs = ReedSolomon::new(data_n, parity_n).ok()?;
            rs.reconstruct(&mut asm.shards).ok()?;
            recovered_now = missing_data as u32;
            self.total_fec_recovered = self.total_fec_recovered.saturating_add(recovered_now);
        }

        let full_len = asm.header.frame_len as usize;
        let mut payload = Vec::with_capacity(full_len);
        for s in asm.shards[..data_n].iter().flatten() {
            payload.extend_from_slice(s);
        }
        payload.truncate(full_len);

        self.last_completed_frame = asm.frame_id;
        let h = asm.header;
        self.current = None;

        Some(DecodedVideoFrame {
            frame_id: h.frame_id,
            tile_gen: h.tile_gen,
            codec: h.codec,
            flags: h.flags,
            width: h.width,
            height: h.height,
            cursor_x: h.cursor_x,
            cursor_y: h.cursor_y,
            payload,
            fec_recovered: recovered_now,
        })
    }
}

pub fn run_video_receiver<F>(
    bind_port: u16,
    cipher: SessionCipher,
    stop: Arc<AtomicBool>,
    on_frame: F,
) -> io::Result<()>
where
    F: FnMut(DecodedVideoFrame),
{
    run_video_receiver_with_drops(bind_port, cipher, stop, None, on_frame)
}

pub fn run_video_receiver_with_drops<F>(
    bind_port: u16,
    mut cipher: SessionCipher,
    stop: Arc<AtomicBool>,
    drop_flag: Option<Arc<AtomicBool>>,
    mut on_frame: F,
) -> io::Result<()>
where
    F: FnMut(DecodedVideoFrame),
{
    let _boost = BoostThreadGuard::new("Pro Audio", false);
    let sock = UdpSocket::bind(("0.0.0.0", bind_port))?;
    tune_udp_socket(&sock, 256 * 1024, 2 * 1024 * 1024, None, Some(100))?;

    let mut asm = VideoAssembler::new();
    let mut last_dropped = 0u32;
    let mut rx_buf = vec![0u8; MAX_UDP_PAYLOAD + 128];
    let mut plain = vec![0u8; MAX_UDP_PAYLOAD + 64];

    while !stop.load(Ordering::Acquire) {
        match sock.recv_from(&mut rx_buf) {
            Ok((n, _)) => {
                if let Ok(pn) = cipher.open_packet(b"dt-vid", &rx_buf[..n], &mut plain) {
                    if let Some(frame) = asm.push_chunk(&plain[..pn]) {
                        on_frame(frame);
                    }
                    if asm.dropped_frames > last_dropped {
                        last_dropped = asm.dropped_frames;
                        if let Some(df) = &drop_flag {
                            df.store(true, Ordering::Release);
                        }
                    }
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => {}
        }
    }
    Ok(())
}
