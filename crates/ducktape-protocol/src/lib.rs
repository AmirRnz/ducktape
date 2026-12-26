use std::fmt;

pub const PROTO_VERSION: u16 = 1;
pub const DEFAULT_DISCOVERY_PORT: u16 = 41970;
pub const DEFAULT_CONTROL_PORT: u16 = 41971;
pub const DEFAULT_INPUT_PORT: u16 = 41972;
pub const DEFAULT_VIDEO_PORT: u16 = 41973;
pub const MULTICAST_ADDR_V4: [u8; 4] = [239, 255, 77, 77];

pub const BEACON_MAGIC: [u8; 4] = *b"DTAP";
pub const INPUT_MAGIC: [u8; 2] = *b"DI";
pub const INPUT_ACK_MAGIC: [u8; 2] = *b"DA";
pub const VIDEO_MAGIC: [u8; 2] = *b"DV";

pub const MAX_INPUT_TAIL_EVENTS: usize = 8;
pub const MAX_UDP_PAYLOAD: usize = 1180;
pub const MAX_CONTROL_FRAME: usize = 32 * 1024 * 1024;

pub const INPUT_FLAG_ACTIVE: u8 = 1 << 0;
pub const INPUT_FLAG_HEARTBEAT: u8 = 1 << 1;
pub const INPUT_FLAG_GAME_MODE_REL: u8 = 1 << 2;

pub const KEY_FLAG_EXTENDED: u8 = 1 << 0;
pub const KEY_FLAG_USE_VK: u8 = 1 << 1;

pub const VIDEO_FLAG_KEYFRAME: u8 = 1 << 0;
pub const VIDEO_FLAG_HAS_CURSOR: u8 = 1 << 1;
pub const VIDEO_FLAG_REFINEMENT: u8 = 1 << 2;

pub const RWIN_INPUT_MOVE: u8 = 1;
pub const RWIN_INPUT_BTN_DOWN: u8 = 2;
pub const RWIN_INPUT_BTN_UP: u8 = 3;
pub const RWIN_INPUT_WHEEL: u8 = 4;
pub const RWIN_INPUT_HWHEEL: u8 = 5;
pub const RWIN_INPUT_KEY_DOWN: u8 = 6;
pub const RWIN_INPUT_KEY_UP: u8 = 7;
pub const RWIN_INPUT_FOCUS_LOST: u8 = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    BufferTooSmall,
    InvalidMagic,
    UnsupportedVersion(u16),
    InvalidVariant(u8),
    InvalidUtf8,
    PayloadTooLarge,
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooSmall => write!(f, "buffer too small"),
            Self::InvalidMagic => write!(f, "invalid packet magic"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported protocol version {v}"),
            Self::InvalidVariant(v) => write!(f, "invalid enum variant {v}"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 string"),
            Self::PayloadTooLarge => write!(f, "payload exceeds max size"),
        }
    }
}

impl std::error::Error for ProtoError {}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceRole {
    Server = 1,
    Client = 2,
}

impl DeviceRole {
    pub fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            1 => Ok(Self::Server),
            2 => Ok(Self::Client),
            _ => Err(ProtoError::InvalidVariant(v)),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MonitorEdge {
    Left = 0,
    Right = 1,
    Top = 2,
    Bottom = 3,
}

impl MonitorEdge {
    pub fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            0 => Ok(Self::Left),
            1 => Ok(Self::Right),
            2 => Ok(Self::Top),
            3 => Ok(Self::Bottom),
            _ => Err(ProtoError::InvalidVariant(v)),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseMode {
    Absolute = 0,
    Relative = 1,
}

impl MouseMode {
    pub fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            0 => Ok(Self::Absolute),
            1 => Ok(Self::Relative),
            _ => Err(ProtoError::InvalidVariant(v)),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscreteEventKind {
    KeyDown = 1,
    KeyUp = 2,
    MouseButtonDown = 3,
    MouseButtonUp = 4,
    MouseWheel = 5,
    MouseHWheel = 6,
    ReleaseAll = 7,
    SwitchActive = 8,
}

impl DiscreteEventKind {
    pub fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            1 => Ok(Self::KeyDown),
            2 => Ok(Self::KeyUp),
            3 => Ok(Self::MouseButtonDown),
            4 => Ok(Self::MouseButtonUp),
            5 => Ok(Self::MouseWheel),
            6 => Ok(Self::MouseHWheel),
            7 => Ok(Self::ReleaseAll),
            8 => Ok(Self::SwitchActive),
            _ => Err(ProtoError::InvalidVariant(v)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiscreteEvent {
    pub ev_id: u32,
    pub kind: DiscreteEventKind,
    pub param1: u16,
    pub param2: u8,
    pub x: i32,
    pub y: i32,
}

impl Default for DiscreteEvent {
    fn default() -> Self {
        Self {
            ev_id: 0,
            kind: DiscreteEventKind::ReleaseAll,
            param1: 0,
            param2: 0,
            x: 0,
            y: 0,
        }
    }
}

impl DiscreteEvent {
    pub const WIRE_LEN: usize = 16;

    pub fn encode_into(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        if out.len() < Self::WIRE_LEN {
            return Err(ProtoError::BufferTooSmall);
        }
        out[0..4].copy_from_slice(&self.ev_id.to_le_bytes());
        out[4] = self.kind as u8;
        out[5..7].copy_from_slice(&self.param1.to_le_bytes());
        out[7] = self.param2;
        out[8..12].copy_from_slice(&self.x.to_le_bytes());
        out[12..16].copy_from_slice(&self.y.to_le_bytes());
        Ok(Self::WIRE_LEN)
    }

    pub fn decode_from(inp: &[u8]) -> Result<Self, ProtoError> {
        if inp.len() < Self::WIRE_LEN {
            return Err(ProtoError::BufferTooSmall);
        }
        Ok(Self {
            ev_id: u32::from_le_bytes(inp[0..4].try_into().unwrap()),
            kind: DiscreteEventKind::from_u8(inp[4])?,
            param1: u16::from_le_bytes(inp[5..7].try_into().unwrap()),
            param2: inp[7],
            x: i32::from_le_bytes(inp[8..12].try_into().unwrap()),
            y: i32::from_le_bytes(inp[12..16].try_into().unwrap()),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputPacket {
    pub seq: u32,
    pub ack_ev: u32,
    pub flags: u8,
    pub mod_mask: u8,
    pub btn_mask: u8,
    pub mouse_mode: MouseMode,
    pub mouse_x: i32,
    pub mouse_y: i32,
    pub event_count: u8,
    pub events: [DiscreteEvent; MAX_INPUT_TAIL_EVENTS],
}

impl InputPacket {
    pub const HEADER_LEN: usize = 23;
    pub const MAX_WIRE_LEN: usize =
        Self::HEADER_LEN + MAX_INPUT_TAIL_EVENTS * DiscreteEvent::WIRE_LEN;

    pub fn encode_into(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        let cnt = (self.event_count as usize).min(MAX_INPUT_TAIL_EVENTS);
        let total = Self::HEADER_LEN + cnt * DiscreteEvent::WIRE_LEN;
        if out.len() < total {
            return Err(ProtoError::BufferTooSmall);
        }
        out[0..2].copy_from_slice(&INPUT_MAGIC);
        out[2..6].copy_from_slice(&self.seq.to_le_bytes());
        out[6..10].copy_from_slice(&self.ack_ev.to_le_bytes());
        out[10] = self.flags;
        out[11] = self.mod_mask;
        out[12] = self.btn_mask;
        out[13] = self.mouse_mode as u8;
        out[14..18].copy_from_slice(&self.mouse_x.to_le_bytes());
        out[18..22].copy_from_slice(&self.mouse_y.to_le_bytes());
        out[22] = cnt as u8;
        let mut off = Self::HEADER_LEN;
        for ev in &self.events[..cnt] {
            off += ev.encode_into(&mut out[off..])?;
        }
        Ok(off)
    }

    pub fn decode_from(inp: &[u8]) -> Result<Self, ProtoError> {
        if inp.len() < Self::HEADER_LEN {
            return Err(ProtoError::BufferTooSmall);
        }
        if inp[0..2] != INPUT_MAGIC {
            return Err(ProtoError::InvalidMagic);
        }
        let cnt = inp[22] as usize;
        if cnt > MAX_INPUT_TAIL_EVENTS {
            return Err(ProtoError::InvalidVariant(inp[22]));
        }
        let expected = Self::HEADER_LEN + cnt * DiscreteEvent::WIRE_LEN;
        if inp.len() < expected {
            return Err(ProtoError::BufferTooSmall);
        }
        let mut events = [DiscreteEvent::default(); MAX_INPUT_TAIL_EVENTS];
        let mut off = Self::HEADER_LEN;
        for slot in &mut events[..cnt] {
            *slot = DiscreteEvent::decode_from(&inp[off..off + DiscreteEvent::WIRE_LEN])?;
            off += DiscreteEvent::WIRE_LEN;
        }
        Ok(Self {
            seq: u32::from_le_bytes(inp[2..6].try_into().unwrap()),
            ack_ev: u32::from_le_bytes(inp[6..10].try_into().unwrap()),
            flags: inp[10],
            mod_mask: inp[11],
            btn_mask: inp[12],
            mouse_mode: MouseMode::from_u8(inp[13])?,
            mouse_x: i32::from_le_bytes(inp[14..18].try_into().unwrap()),
            mouse_y: i32::from_le_bytes(inp[18..22].try_into().unwrap()),
            event_count: cnt as u8,
            events,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputAckPacket {
    pub ack_ev: u32,
    pub echo_seq: u32,
    pub rx_ts_us: u64,
    pub loss_hint_bps: u16,
}

impl InputAckPacket {
    pub const WIRE_LEN: usize = 20;

    pub fn encode_into(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        if out.len() < Self::WIRE_LEN {
            return Err(ProtoError::BufferTooSmall);
        }
        out[0..2].copy_from_slice(&INPUT_ACK_MAGIC);
        out[2..6].copy_from_slice(&self.ack_ev.to_le_bytes());
        out[6..10].copy_from_slice(&self.echo_seq.to_le_bytes());
        out[10..18].copy_from_slice(&self.rx_ts_us.to_le_bytes());
        out[18..20].copy_from_slice(&self.loss_hint_bps.to_le_bytes());
        Ok(Self::WIRE_LEN)
    }

    pub fn decode_from(inp: &[u8]) -> Result<Self, ProtoError> {
        if inp.len() < Self::WIRE_LEN {
            return Err(ProtoError::BufferTooSmall);
        }
        if inp[0..2] != INPUT_ACK_MAGIC {
            return Err(ProtoError::InvalidMagic);
        }
        Ok(Self {
            ack_ev: u32::from_le_bytes(inp[2..6].try_into().unwrap()),
            echo_seq: u32::from_le_bytes(inp[6..10].try_into().unwrap()),
            rx_ts_us: u64::from_le_bytes(inp[10..18].try_into().unwrap()),
            loss_hint_bps: u16::from_le_bytes(inp[18..20].try_into().unwrap()),
        })
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    DuckTileLossless = 1,
    DuckTileMotion = 2,
    H264AnnexB = 3,
}

impl VideoCodec {
    pub fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            1 => Ok(Self::DuckTileLossless),
            2 => Ok(Self::DuckTileMotion),
            3 => Ok(Self::H264AnnexB),
            _ => Err(ProtoError::InvalidVariant(v)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoChunkHeader {
    pub codec: VideoCodec,
    pub flags: u8,
    pub frame_id: u32,
    pub tile_gen: u32,
    pub chunk_idx: u16,
    pub data_chunks: u16,
    pub parity_chunks: u16,
    pub frame_len: u32,
    pub width: u16,
    pub height: u16,
    pub cursor_x: i16,
    pub cursor_y: i16,
}

impl VideoChunkHeader {
    pub const WIRE_LEN: usize = 30;

    pub fn encode_into(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        if out.len() < Self::WIRE_LEN {
            return Err(ProtoError::BufferTooSmall);
        }
        out[0..2].copy_from_slice(&VIDEO_MAGIC);
        out[2] = self.codec as u8;
        out[3] = self.flags;
        out[4..8].copy_from_slice(&self.frame_id.to_le_bytes());
        out[8..12].copy_from_slice(&self.tile_gen.to_le_bytes());
        out[12..14].copy_from_slice(&self.chunk_idx.to_le_bytes());
        out[14..16].copy_from_slice(&self.data_chunks.to_le_bytes());
        out[16..18].copy_from_slice(&self.parity_chunks.to_le_bytes());
        out[18..22].copy_from_slice(&self.frame_len.to_le_bytes());
        out[22..24].copy_from_slice(&self.width.to_le_bytes());
        out[24..26].copy_from_slice(&self.height.to_le_bytes());
        out[26..28].copy_from_slice(&self.cursor_x.to_le_bytes());
        out[28..30].copy_from_slice(&self.cursor_y.to_le_bytes());
        Ok(Self::WIRE_LEN)
    }

    pub fn decode_from(inp: &[u8]) -> Result<Self, ProtoError> {
        if inp.len() < Self::WIRE_LEN {
            return Err(ProtoError::BufferTooSmall);
        }
        if inp[0..2] != VIDEO_MAGIC {
            return Err(ProtoError::InvalidMagic);
        }
        Ok(Self {
            codec: VideoCodec::from_u8(inp[2])?,
            flags: inp[3],
            frame_id: u32::from_le_bytes(inp[4..8].try_into().unwrap()),
            tile_gen: u32::from_le_bytes(inp[8..12].try_into().unwrap()),
            chunk_idx: u16::from_le_bytes(inp[12..14].try_into().unwrap()),
            data_chunks: u16::from_le_bytes(inp[14..16].try_into().unwrap()),
            parity_chunks: u16::from_le_bytes(inp[16..18].try_into().unwrap()),
            frame_len: u32::from_le_bytes(inp[18..22].try_into().unwrap()),
            width: u16::from_le_bytes(inp[22..24].try_into().unwrap()),
            height: u16::from_le_bytes(inp[24..26].try_into().unwrap()),
            cursor_x: i16::from_le_bytes(inp[26..28].try_into().unwrap()),
            cursor_y: i16::from_le_bytes(inp[28..30].try_into().unwrap()),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveryBeacon {
    pub version: u16,
    pub role: DeviceRole,
    pub device_id: [u8; 16],
    pub pubkey: [u8; 32],
    pub control_port: u16,
    pub input_port: u16,
    pub video_port: u16,
    pub hostname: String,
}

impl DiscoveryBeacon {
    pub const MIN_LEN: usize = 4 + 2 + 1 + 16 + 32 + 2 + 2 + 2 + 1; // 62 bytes

    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        let name_bytes = self.hostname.as_bytes();
        let name_len = name_bytes.len().min(64);
        let mut out = Vec::with_capacity(Self::MIN_LEN + name_len);
        out.extend_from_slice(&BEACON_MAGIC);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.push(self.role as u8);
        out.extend_from_slice(&self.device_id);
        out.extend_from_slice(&self.pubkey);
        out.extend_from_slice(&self.control_port.to_le_bytes());
        out.extend_from_slice(&self.input_port.to_le_bytes());
        out.extend_from_slice(&self.video_port.to_le_bytes());
        out.push(name_len as u8);
        out.extend_from_slice(&name_bytes[..name_len]);
        Ok(out)
    }

    pub fn decode(inp: &[u8]) -> Result<Self, ProtoError> {
        if inp.len() < Self::MIN_LEN {
            return Err(ProtoError::BufferTooSmall);
        }
        if inp[0..4] != BEACON_MAGIC {
            return Err(ProtoError::InvalidMagic);
        }
        let version = u16::from_le_bytes(inp[4..6].try_into().unwrap());
        if version != PROTO_VERSION {
            return Err(ProtoError::UnsupportedVersion(version));
        }
        let role = DeviceRole::from_u8(inp[6])?;
        let mut device_id = [0u8; 16];
        device_id.copy_from_slice(&inp[7..23]);
        let mut pubkey = [0u8; 32];
        pubkey.copy_from_slice(&inp[23..55]);
        let control_port = u16::from_le_bytes(inp[55..57].try_into().unwrap());
        let input_port = u16::from_le_bytes(inp[57..59].try_into().unwrap());
        let video_port = u16::from_le_bytes(inp[59..61].try_into().unwrap());
        let name_len = inp[61] as usize;
        if inp.len() < Self::MIN_LEN + name_len {
            return Err(ProtoError::BufferTooSmall);
        }
        let hostname = std::str::from_utf8(&inp[62..62 + name_len])
            .map_err(|_| ProtoError::InvalidUtf8)?
            .to_string();
        Ok(Self {
            version,
            role,
            device_id,
            pubkey,
            control_port,
            input_port,
            video_port,
            hostname,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlMsg {
    Hello {
        version: u16,
        role: DeviceRole,
        device_id: [u8; 16],
        static_pub: [u8; 32],
        hostname: String,
        screen_w: u16,
        screen_h: u16,
        dpi_pct: u16,
        h264_hw: bool,
        input_port: u16,
        video_port: u16,
    },
    PairInit {
        eph_pub: [u8; 32],
        salt: [u8; 16],
        device_id: [u8; 16],
        static_pub: [u8; 32],
        hostname: String,
    },
    PairChallenge {
        eph_pub: [u8; 32],
        mac: [u8; 32],
        device_id: [u8; 16],
        static_pub: [u8; 32],
        hostname: String,
    },
    PairConfirm {
        mac: [u8; 32],
    },
    PairReject {
        reason: String,
    },
    AuthSessionInit {
        eph_pub: [u8; 32],
        nonce: [u8; 16],
        mac: [u8; 32],
    },
    AuthSessionAck {
        eph_pub: [u8; 32],
        nonce: [u8; 16],
        mac: [u8; 32],
    },
    DisplayWake {
        width: u16,
        height: u16,
        seamless_window: bool,
        title: String,
    },
    DisplaySleep,
    CursorShape {
        hash: u64,
        kind: u8,
        width: u16,
        height: u16,
        hot_x: u16,
        hot_y: u16,
        data: Vec<u8>,
    },
    ClipboardText {
        seq: u64,
        text: String,
    },
    ClipboardImageLz4 {
        seq: u64,
        raw_len: u32,
        lz4_dib: Vec<u8>,
    },
    StatsFeedback {
        rtt_us: u32,
        loss_ppm: u32,
        fec_recovered: u32,
        decode_us: u32,
        fps: u16,
        prefer_codec: u8,
    },
    Ping {
        ts_us: u64,
    },
    Pong {
        ts_us: u64,
    },
    RequestKeyframe,
    RemoteWindowInput {
        kind: u8,
        x: i32,
        y: i32,
        param1: u16,
        param2: u8,
    },
    RemoteWindowResize {
        width: u16,
        height: u16,
    },
    RemoteWindowClose,
}

struct BufWriter<'a>(&'a mut Vec<u8>);

impl<'a> BufWriter<'a> {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.0.push(u8::from(v));
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn fixed<const N: usize>(&mut self, b: &[u8; N]) {
        self.0.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        let b = s.as_bytes();
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
}

struct BufReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> BufReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], ProtoError> {
        if self.pos + n > self.buf.len() {
            return Err(ProtoError::BufferTooSmall);
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, ProtoError> {
        Ok(self.take(1)?[0])
    }
    fn bool(&mut self) -> Result<bool, ProtoError> {
        Ok(self.u8()? != 0)
    }
    fn u16(&mut self) -> Result<u16, ProtoError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, ProtoError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, ProtoError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], ProtoError> {
        let mut arr = [0u8; N];
        arr.copy_from_slice(self.take(N)?);
        Ok(arr)
    }
    fn bytes(&mut self) -> Result<Vec<u8>, ProtoError> {
        let len = self.u32()? as usize;
        if len > MAX_CONTROL_FRAME {
            return Err(ProtoError::PayloadTooLarge);
        }
        Ok(self.take(len)?.to_vec())
    }
    fn str(&mut self) -> Result<String, ProtoError> {
        let b = self.bytes()?;
        String::from_utf8(b).map_err(|_| ProtoError::InvalidUtf8)
    }
}

impl ControlMsg {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(128);
        let mut w = BufWriter(&mut out);
        match self {
            Self::Hello {
                version,
                role,
                device_id,
                static_pub,
                hostname,
                screen_w,
                screen_h,
                dpi_pct,
                h264_hw,
                input_port,
                video_port,
            } => {
                w.u8(1);
                w.u16(*version);
                w.u8(*role as u8);
                w.fixed(device_id);
                w.fixed(static_pub);
                w.str(hostname);
                w.u16(*screen_w);
                w.u16(*screen_h);
                w.u16(*dpi_pct);
                w.bool(*h264_hw);
                w.u16(*input_port);
                w.u16(*video_port);
            }
            Self::PairInit {
                eph_pub,
                salt,
                device_id,
                static_pub,
                hostname,
            } => {
                w.u8(2);
                w.fixed(eph_pub);
                w.fixed(salt);
                w.fixed(device_id);
                w.fixed(static_pub);
                w.str(hostname);
            }
            Self::PairChallenge {
                eph_pub,
                mac,
                device_id,
                static_pub,
                hostname,
            } => {
                w.u8(3);
                w.fixed(eph_pub);
                w.fixed(mac);
                w.fixed(device_id);
                w.fixed(static_pub);
                w.str(hostname);
            }
            Self::PairConfirm { mac } => {
                w.u8(4);
                w.fixed(mac);
            }
            Self::PairReject { reason } => {
                w.u8(5);
                w.str(reason);
            }
            Self::AuthSessionInit {
                eph_pub,
                nonce,
                mac,
            } => {
                w.u8(6);
                w.fixed(eph_pub);
                w.fixed(nonce);
                w.fixed(mac);
            }
            Self::AuthSessionAck {
                eph_pub,
                nonce,
                mac,
            } => {
                w.u8(7);
                w.fixed(eph_pub);
                w.fixed(nonce);
                w.fixed(mac);
            }
            Self::DisplayWake {
                width,
                height,
                seamless_window,
                title,
            } => {
                w.u8(8);
                w.u16(*width);
                w.u16(*height);
                w.bool(*seamless_window);
                w.str(title);
            }
            Self::DisplaySleep => {
                w.u8(9);
            }
            Self::CursorShape {
                hash,
                kind,
                width,
                height,
                hot_x,
                hot_y,
                data,
            } => {
                w.u8(10);
                w.u64(*hash);
                w.u8(*kind);
                w.u16(*width);
                w.u16(*height);
                w.u16(*hot_x);
                w.u16(*hot_y);
                w.bytes(data);
            }
            Self::ClipboardText { seq, text } => {
                w.u8(11);
                w.u64(*seq);
                w.str(text);
            }
            Self::ClipboardImageLz4 {
                seq,
                raw_len,
                lz4_dib,
            } => {
                w.u8(12);
                w.u64(*seq);
                w.u32(*raw_len);
                w.bytes(lz4_dib);
            }
            Self::StatsFeedback {
                rtt_us,
                loss_ppm,
                fec_recovered,
                decode_us,
                fps,
                prefer_codec,
            } => {
                w.u8(13);
                w.u32(*rtt_us);
                w.u32(*loss_ppm);
                w.u32(*fec_recovered);
                w.u32(*decode_us);
                w.u16(*fps);
                w.u8(*prefer_codec);
            }
            Self::Ping { ts_us } => {
                w.u8(14);
                w.u64(*ts_us);
            }
            Self::Pong { ts_us } => {
                w.u8(15);
                w.u64(*ts_us);
            }
            Self::RequestKeyframe => {
                w.u8(16);
            }
            Self::RemoteWindowInput {
                kind,
                x,
                y,
                param1,
                param2,
            } => {
                w.u8(17);
                w.u8(*kind);
                w.u32(*x as u32);
                w.u32(*y as u32);
                w.u16(*param1);
                w.u8(*param2);
            }
            Self::RemoteWindowResize { width, height } => {
                w.u8(18);
                w.u16(*width);
                w.u16(*height);
            }
            Self::RemoteWindowClose => {
                w.u8(19);
            }
        }
        out
    }

    pub fn decode(inp: &[u8]) -> Result<Self, ProtoError> {
        let mut r = BufReader::new(inp);
        let tag = r.u8()?;
        match tag {
            1 => Ok(Self::Hello {
                version: r.u16()?,
                role: DeviceRole::from_u8(r.u8()?)?,
                device_id: r.fixed()?,
                static_pub: r.fixed()?,
                hostname: r.str()?,
                screen_w: r.u16()?,
                screen_h: r.u16()?,
                dpi_pct: r.u16()?,
                h264_hw: r.bool()?,
                input_port: r.u16()?,
                video_port: r.u16()?,
            }),
            2 => Ok(Self::PairInit {
                eph_pub: r.fixed()?,
                salt: r.fixed()?,
                device_id: r.fixed()?,
                static_pub: r.fixed()?,
                hostname: r.str()?,
            }),
            3 => Ok(Self::PairChallenge {
                eph_pub: r.fixed()?,
                mac: r.fixed()?,
                device_id: r.fixed()?,
                static_pub: r.fixed()?,
                hostname: r.str()?,
            }),
            4 => Ok(Self::PairConfirm { mac: r.fixed()? }),
            5 => Ok(Self::PairReject { reason: r.str()? }),
            6 => Ok(Self::AuthSessionInit {
                eph_pub: r.fixed()?,
                nonce: r.fixed()?,
                mac: r.fixed()?,
            }),
            7 => Ok(Self::AuthSessionAck {
                eph_pub: r.fixed()?,
                nonce: r.fixed()?,
                mac: r.fixed()?,
            }),
            8 => Ok(Self::DisplayWake {
                width: r.u16()?,
                height: r.u16()?,
                seamless_window: r.bool()?,
                title: r.str()?,
            }),
            9 => Ok(Self::DisplaySleep),
            10 => Ok(Self::CursorShape {
                hash: r.u64()?,
                kind: r.u8()?,
                width: r.u16()?,
                height: r.u16()?,
                hot_x: r.u16()?,
                hot_y: r.u16()?,
                data: r.bytes()?,
            }),
            11 => Ok(Self::ClipboardText {
                seq: r.u64()?,
                text: r.str()?,
            }),
            12 => Ok(Self::ClipboardImageLz4 {
                seq: r.u64()?,
                raw_len: r.u32()?,
                lz4_dib: r.bytes()?,
            }),
            13 => Ok(Self::StatsFeedback {
                rtt_us: r.u32()?,
                loss_ppm: r.u32()?,
                fec_recovered: r.u32()?,
                decode_us: r.u32()?,
                fps: r.u16()?,
                prefer_codec: r.u8()?,
            }),
            14 => Ok(Self::Ping { ts_us: r.u64()? }),
            15 => Ok(Self::Pong { ts_us: r.u64()? }),
            16 => Ok(Self::RequestKeyframe),
            17 => Ok(Self::RemoteWindowInput {
                kind: r.u8()?,
                x: r.u32()? as i32,
                y: r.u32()? as i32,
                param1: r.u16()?,
                param2: r.u8()?,
            }),
            18 => Ok(Self::RemoteWindowResize {
                width: r.u16()?,
                height: r.u16()?,
            }),
            19 => Ok(Self::RemoteWindowClose),
            _ => Err(ProtoError::InvalidVariant(tag)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_packet_roundtrip_zero_alloc() {
        let mut events = [DiscreteEvent::default(); MAX_INPUT_TAIL_EVENTS];
        events[0] = DiscreteEvent {
            ev_id: 42,
            kind: DiscreteEventKind::KeyDown,
            param1: 0x1E,
            param2: KEY_FLAG_EXTENDED,
            x: 0,
            y: 0,
        };
        events[1] = DiscreteEvent {
            ev_id: 43,
            kind: DiscreteEventKind::MouseButtonDown,
            param1: 1,
            param2: 0,
            x: -1920,
            y: 1080,
        };
        let pkt = InputPacket {
            seq: 999_111,
            ack_ev: 41,
            flags: INPUT_FLAG_ACTIVE,
            mod_mask: 0b0000_0101,
            btn_mask: 0b0000_0001,
            mouse_mode: MouseMode::Absolute,
            mouse_x: 1366,
            mouse_y: 768,
            event_count: 2,
            events,
        };
        let mut buf = [0u8; InputPacket::MAX_WIRE_LEN];
        let n = pkt.encode_into(&mut buf).unwrap();
        assert_eq!(n, InputPacket::HEADER_LEN + 2 * DiscreteEvent::WIRE_LEN);
        let decoded = InputPacket::decode_from(&buf[..n]).unwrap();
        assert_eq!(decoded.seq, pkt.seq);
        assert_eq!(decoded.ack_ev, pkt.ack_ev);
        assert_eq!(decoded.event_count, 2);
        assert_eq!(decoded.events[0], events[0]);
        assert_eq!(decoded.events[1], events[1]);
    }

    #[test]
    fn input_ack_and_video_chunk_roundtrip() {
        let ack = InputAckPacket {
            ack_ev: 50,
            echo_seq: 1234,
            rx_ts_us: 987_654_321,
            loss_hint_bps: 150,
        };
        let mut buf = [0u8; 64];
        let n = ack.encode_into(&mut buf).unwrap();
        assert_eq!(InputAckPacket::decode_from(&buf[..n]).unwrap(), ack);

        let vh = VideoChunkHeader {
            codec: VideoCodec::DuckTileLossless,
            flags: VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_HAS_CURSOR,
            frame_id: 77,
            tile_gen: 12,
            chunk_idx: 3,
            data_chunks: 10,
            parity_chunks: 2,
            frame_len: 10240,
            width: 1366,
            height: 768,
            cursor_x: -12,
            cursor_y: 450,
        };
        let vn = vh.encode_into(&mut buf).unwrap();
        assert_eq!(VideoChunkHeader::decode_from(&buf[..vn]).unwrap(), vh);
    }

    #[test]
    fn beacon_and_control_roundtrip() {
        let b = DiscoveryBeacon {
            version: PROTO_VERSION,
            role: DeviceRole::Server,
            device_id: [0xAB; 16],
            pubkey: [0xCD; 32],
            control_port: DEFAULT_CONTROL_PORT,
            input_port: DEFAULT_INPUT_PORT,
            video_port: DEFAULT_VIDEO_PORT,
            hostname: "DESKTOP-GAMING".into(),
        };
        let raw = b.encode().unwrap();
        assert_eq!(DiscoveryBeacon::decode(&raw).unwrap(), b);

        let msgs = [
            ControlMsg::Hello {
                version: PROTO_VERSION,
                role: DeviceRole::Client,
                device_id: [1; 16],
                static_pub: [2; 32],
                hostname: "WORKSTATION-2".into(),
                screen_w: 1366,
                screen_h: 768,
                dpi_pct: 100,
                h264_hw: false,
                input_port: DEFAULT_INPUT_PORT,
                video_port: DEFAULT_VIDEO_PORT,
            },
            ControlMsg::DisplayWake {
                width: 1366,
                height: 768,
                seamless_window: true,
                title: "VS Code".into(),
            },
            ControlMsg::DisplaySleep,
            ControlMsg::ClipboardText {
                seq: 9,
                text: "hello ducktape 🦆".into(),
            },
            ControlMsg::StatsFeedback {
                rtt_us: 1850,
                loss_ppm: 120,
                fec_recovered: 3,
                decode_us: 410,
                fps: 60,
                prefer_codec: 1,
            },
            ControlMsg::RemoteWindowInput {
                kind: RWIN_INPUT_BTN_DOWN,
                x: 245,
                y: 118,
                param1: 1,
                param2: 0,
            },
            ControlMsg::RemoteWindowResize {
                width: 1280,
                height: 820,
            },
            ControlMsg::RemoteWindowClose,
        ];
        for msg in msgs {
            let bytes = msg.encode();
            assert_eq!(ControlMsg::decode(&bytes).unwrap(), msg);
        }
    }

    #[test]
    fn reject_truncated_packets() {
        assert_eq!(InputPacket::decode_from(&[0u8; 4]), Err(ProtoError::BufferTooSmall));
        assert_eq!(
            VideoChunkHeader::decode_from(&[b'X'; 30]),
            Err(ProtoError::InvalidMagic)
        );
    }
}
